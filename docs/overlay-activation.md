# Dictation hotkey and the first sound

In **Overlay only** mode press the shortcut to start, then again to finish. **Starting microphone…** changes to **Listening** on the first packet. If the overlay says **Microphone stopped**, check Studio for the device or configuration error. A full buffer stops input so accepted audio can drain. Review any pending work in [Recovery](recording-recovery.md).

## What could delay listening

The Windows listener receives `WM_HOTKEY` on key-down. Key release matters when injecting a paste after completion. Opening does not wait for release or launch a new program. Studio has an existing overlay thread.

Previously the listener set an overlay flag and asked Studio to repaint. Studio's next background tick resolved the speech configuration, including package checks, before subscribing to the microphone. The waveform consumer could wait for model setup as well. The direct input path could wait for the consumer before opening the device. The old label could say **Listening** before any input arrived.

While idle, Studio makes the current settings available to the hotkey. Changing Private mode, storage or retention withdraws the old settings. A simultaneous key press waits for the edit or starts first and locks those controls. The snapshot holds no audio or open device. Privacy and recovery checks still apply.

A worker takes its own subscription or starts a direct input before speech package validation and model loading. The input thread feeds the meter and a bounded queue while speech components load. The recorder drains the queue in order. An already-running Studio session remains the owner. If another session is still draining, Studio waits for a safe handoff.

The shortcut adds no always-on recording or pre-key history. A shared device can deliver a packet spanning the key. When a lease joins a running master, its input reader compares the monotonic key time to the first frame's monotonic timestamp and rounds the discarded frame count up before the meter, buffer or recorder sees the packet. The callback estimates the first frame from WASAPI packet spacing and callback age before conversion and queuing. Wall-clock changes cannot move that cut. A direct device or a new master starts after authorization, so even a backdated first UTC stamp keeps the entire first packet. Detector pre-roll stays inside this session. The shortcut never arms sharing. A Studio started with `--no-capture` rejects capture. Closing an overlay-only input stops collection while the existing models drain the accepted audio. Closing an overlay over an already-running Studio leaves that session running. A timed-out completion does not paste an incomplete document or release an incomplete popup batch.

On the finishing shortcut, an overlay that owns its microphone and is still waiting for its first final window gets up to 20 seconds to drain. Subsequent windows and a running Studio session keep the six-second budget. Completion can return earlier. Dismissing the overlay or missing the deadline prevents a delayed paste. Studio checks the foreground window, process and thread at the shortcut, before copying and again before injecting Ctrl+V. If the target changes, review the document in Studio. A switch between tabs inside the same window cannot be detected by this check.

The finishing shortcut also pins the unique draft identifier and the revision of the typed appendix. Speech can still finish during the drain. At completion Studio records the finalized line count and rechecks all three values while taking the copy snapshot. A different draft, an appendix edit or a new line after completion cancels the copy. If the document changes during the clipboard write, Studio skips paste and keeps the document open for review.

### Custom microphone drivers

Rust implementations of `MicCaptureDriver` that construct `CapturedAudioChunk` must supply `first_frame: std::time::Instant` for the first sample before queuing the packet. Keep `captured_at` for UTC labels. A timestamp taken on the receiving thread would include any queue delay. This field stays in process. Existing CLI options, saved settings and the IPC frame format are unchanged.

## Limits and diagnostics

The extra queue holds at most 4,096 packets or 2,097,152 mono samples (8 MiB of f32 PCM), whichever comes first. At 3,072 packets or 1,572,864 samples, the worker requests a stop and drains accepted packets. At 10 ms per packet and 48 kHz the earlier trigger is about 30.7 seconds. Normal packets are available immediately. A hard overrun is reported. If model setup fails before the recorder starts, the worker hands accepted audio to the original library's recovery queue when recognition or retention was requested. Retry is explicit and local. Unsaved memory cannot survive process exit.

In Studio's **Event Log**, look for `Dictation activation` and expand its fields after closing the overlay. Each duration uses a monotonic clock from dispatch, in microseconds. The audio boundary uses timestamped PCM. No transcript, audio or endpoint identifier is in these timing events.

| Field | Meaning |
| --- | --- |
| `request_us` | Worker requests a new microphone input |
| `first_packet_us` | First accepted PCM, or the first microphone meter update if Studio was already receiving audio |
| `overlay_frame_us` | First successful layered-window update, independent of input |
| `waveform_us` | First microphone waveform bins available to Studio |
| `overlay_waveform_us` | First successful overlay update with a new bin in the visible time range. The rolling meter intentionally trails input by 35 ms. |
| `configuration_us` | Selected model and detector configuration checked |
| `recorder_us` | Recorder starts consuming buffered audio |
| `partial_us` | First nonempty microphone word hypothesis, when supported |
| `recognized_us` | First locally recognized content, before persistence |
| `finalized_us` | First final nonempty microphone window |
| `peak_buffer_samples` and `pressure` | High-water occupancy and whether capture had to pause |

A missing field value means the milestone was not observed before the report. A fresh Windows input also emits `Microphone device startup` with configuration, stream play and first nonempty CPAL callback times measured from the start of device setup. Reusing an existing stream does not create a new CPAL startup. Neither clock measures physical key travel, hardware latency before Windows delivers a key, nor the display compositor.

If the meter starts late, compare the request, device startup, first packet and waveform fields. If those are early but words appear late, check configuration, recorder and partial times. An early first packet with a late overlay frame points to a display delay.

## Synthetic qualification

The same Windows desktop ran both release profiles with `tinyasr-cpu`. Dot was compiled into one profile and remained disconnected and disarmed. The test uses a separate temporary app home, a synthetic microphone driver, the Studio shortcut opening path, the actual session worker, an isolated daemon and the normal WAV writer. No native window, clipboard, audio device, installed recorder or Dot service participated.

The 16 kHz source publishes 160 frames every 10 ms. Earlier complete packets cannot be replayed. A five-sample onset begins at the simulated key, and a nonzero extra sample marks the tail. WAV verification checks every f32 bit across all saved windows. The test withholds the main Studio tick in the delayed cases. This demonstrates a possible cause of lost speech. We have no physical timing from the work computer. Cold and resident cases use the same generated Microsoft David sentence through English INT4 TinyASR. The TinyASR trials with voice activity detection (VAD) also delay the UI and disable both recording and transcript retention. Those cases verify the first, middle and last spoken words and that no WAV was retained.

Tables show nearest-rank median (p50) / p95 in milliseconds, except for sample and file counts. For these small groups p95 is the slowest observation. “First frame” is the simulated device's first publication. “Waveform”, “Draft” and “Text” are observed in Studio by a test observer polling every 2 ms. “Text” can be the first locally recognized window before saving. “Exact WAV” is the number of complete, bit-identical recordings over attempts. Lost samples count whole source packets skipped before subscription.

### Before the change

The baseline used the original launch order on `da4f646` with the clocked test driver. The old path started on the first simulated Studio tick. Each simulated UI stall lost all 11,200 initial samples. With no injected delay, the model cases missed 320 or 480 samples before subscription. The control with no speech engine and an immediate UI tick kept the onset.

| Build | Case | n | Subscribe | First frame | Waveform | Draft | Text | Lost samples | Exact WAV |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Standalone | Overlay only | 10 | 0.14 / 0.20 | 10.33 / 10.47 | 22.86 / 24.77 | — | — | 0 / 0 | 10/10 |
| Standalone | UI delayed 700 ms | 5 | 700.9 / 701.7 | 710.3 / 710.5 | 723.1 / 724.3 | — | — | 11,200 / 11,200 | 0/5 |
| Standalone | Cold TinyASR | 4 | 31.68 / 34.92 | 40.15 / 40.81 | 466.7 / 553.8 | 852.9 / 856.8 | 2235.9 / 2252.8 | 480 / 480 | 0/4 |
| Standalone | Resident TinyASR | 4 | 32.45 / 38.39 | 40.30 / 40.46 | 62.91 / 76.79 | 853.2 / 855.0 | 2244.4 / 2259.7 | 480 / 480 | 0/4 |
| Dot | Overlay only | 10 | 0.13 / 0.17 | 10.36 / 10.54 | 22.96 / 24.72 | — | — | 0 / 0 | 10/10 |
| Dot | UI delayed 700 ms | 5 | 701.7 / 702.1 | 710.4 / 710.5 | 723.8 / 725.8 | — | — | 11,200 / 11,200 | 0/5 |
| Dot | Cold TinyASR | 4 | 31.00 / 33.76 | 40.20 / 40.48 | 465.4 / 504.1 | 843.6 / 852.7 | 2236.2 / 2240.9 | 480 / 480 | 0/4 |
| Dot | Resident TinyASR | 4 | 30.02 / 31.02 | 40.30 / 40.62 | 54.49 / 55.76 | 844.3 / 846.1 | 2231.7 / 2264.9 | 480 / 480 | 0/4 |

### With early input

Across both profiles, 46 of 46 recorded cases retained every sample, including the tail. With a delayed UI, the first device publication arrived in 10.25 ms at the median and 10.46 ms at p95. The new queue admitted that packet at 10.92 / 16.47 ms. In cold model cases the median waveform appeared at 12.31 ms. The recorder began consuming queued packets at 326.2 ms and the first draft appeared at 814.0 ms. With storage off, all four VAD checks recognized the beginning and end.

| Build | Case | n | Subscribe | First frame | Waveform | Draft | Text | Lost samples | Exact WAV |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Standalone | Overlay only | 10 | 0.21 / 0.33 | 10.24 / 10.46 | 12.26 / 13.34 | — | — | 0 / 0 | 10/10 |
| Standalone | UI delayed 700 ms | 5 | 0.17 / 0.22 | 10.40 / 10.46 | 12.21 / 17.47 | — | — | 0 / 0 | 5/5 |
| Standalone | Cold TinyASR | 4 | 0.18 / 0.28 | 10.12 / 10.29 | 11.63 / 14.13 | 813.0 / 823.0 | 2220.2 / 2241.0 | 0 / 0 | 4/4 |
| Standalone | Resident TinyASR | 4 | 0.19 / 0.22 | 10.27 / 10.32 | 11.83 / 12.15 | 816.2 / 824.0 | 2222.9 / 2239.5 | 0 / 0 | 4/4 |
| Standalone | Cold VAD, UI delayed | 1 | 0.15 / 0.15 | 10.22 / 10.22 | 12.24 / 12.24 | 814.5 / 814.5 | 2208.4 / 2208.4 | 0 / 0 | off |
| Standalone | Resident VAD, UI delayed | 1 | 0.19 / 0.19 | 10.50 / 10.50 | 17.05 / 17.05 | 812.6 / 812.6 | 2243.2 / 2243.2 | 0 / 0 | off |
| Dot | Overlay only | 10 | 0.21 / 0.24 | 10.33 / 10.48 | 12.33 / 12.72 | — | — | 0 / 0 | 10/10 |
| Dot | UI delayed 700 ms | 5 | 0.18 / 0.22 | 10.23 / 10.26 | 12.27 / 13.73 | — | — | 0 / 0 | 5/5 |
| Dot | Cold TinyASR | 4 | 0.24 / 0.53 | 10.19 / 10.47 | 12.56 / 17.23 | 814.0 / 826.2 | 2215.3 / 2240.3 | 0 / 0 | 4/4 |
| Dot | Resident TinyASR | 4 | 0.19 / 0.20 | 10.16 / 10.42 | 11.77 / 12.18 | 814.9 / 823.3 | 2225.2 / 2243.7 | 0 / 0 | 4/4 |
| Dot | Cold VAD, UI delayed | 1 | 0.15 / 0.15 | 10.35 / 10.35 | 13.37 / 13.37 | 812.7 / 812.7 | 2209.0 / 2209.0 | 0 / 0 | off |
| Dot | Resident VAD, UI delayed | 1 | 0.18 / 0.18 | 10.11 / 10.11 | 11.61 / 11.61 | 815.5 / 815.5 | 2230.4 / 2230.4 | 0 / 0 | off |

### Internal stages after the change

These measurements come from the actual worker. The waveform and draft columns above are the test observer's view. The final column here counts samples in the extra queue.

| Build | Case | n | PCM admitted | Checked | Recorder | Partial | First final | Peak samples |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Standalone | UI delayed 700 ms | 5 | 10.96 / 16.47 | 0.40 / 0.53 | 10.97 / 16.47 | — | — | 160 / 160 |
| Standalone | Cold TinyASR | 4 | 10.64 / 11.65 | 26.89 / 27.95 | 316.4 / 385.1 | 812.5 / 821.5 | 2239.3 / 2258.9 | 4,960 / 6,080 |
| Standalone | Resident TinyASR | 4 | 10.79 / 10.84 | 28.59 / 29.49 | 36.36 / 36.79 | 814.7 / 821.5 | 2242.0 / 2259.1 | 480 / 480 |
| Dot | UI delayed 700 ms | 5 | 10.78 / 11.23 | 0.45 / 0.53 | 10.79 / 11.23 | — | — | 160 / 160 |
| Dot | Cold TinyASR | 4 | 11.07 / 16.28 | 26.69 / 28.66 | 326.2 / 414.6 | 812.5 / 824.7 | 2234.6 / 2259.0 | 5,120 / 6,560 |
| Dot | Resident TinyASR | 4 | 10.69 / 10.94 | 27.88 / 29.39 | 35.38 / 37.12 | 812.4 / 822.8 | 2245.2 / 2263.6 | 480 / 480 |

### Review follow-up

We repeated all 50 release trials across Standalone and Dot after the microphone timing, cold-start and storage changes. All 46 cases with recording enabled retained the entire source, and all four storage-off VAD trials retained no file and recognized the expected words. Each row below pools the two profiles. Times are p50 / p95 in milliseconds. **Admitted** measures the first accepted packet at the input queue, independently of the device's publication time and the ASR response.

| Case | n | First frame | Admitted | Waveform | Draft | Text | Lost samples |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Immediate UI | 20 | 10.36 / 10.47 | 10.89 / 11.59 | 12.33 / 13.04 | — | — | 0 |
| UI delayed 700 ms | 10 | 10.14 / 10.50 | 10.87 / 11.11 | 11.87 / 12.60 | — | — | 0 |
| Cold TinyASR | 8 | 10.42 / 10.63 | 11.08 / 11.58 | 12.16 / 13.62 | 817.78 / 822.36 | 2239.00 / 2265.96 | 0 |
| Resident TinyASR | 8 | 10.28 / 10.50 | 10.87 / 11.12 | 12.22 / 13.13 | 822.80 / 824.31 | 2245.77 / 2271.99 | 0 |
| VAD, delayed UI, storage off | 4 | 10.10 / 10.39 | 11.04 / 14.35 | 12.53 / 16.34 | 823.14 / 1108.87 | 2252.87 / 3571.30 | 0 |

The slowest VAD trial took 3.57 seconds to produce recognized words. Its input queue accepted the first packet after 14.35 ms.

A separate deterministic test joins an existing stream while its UTC timestamps are three seconds slow, exact or three seconds fast. It excludes all pre-key samples, preserves the 3,281 authorized samples and checks the first meter batch. A fresh direct input keeps its whole first callback. A synthetic first recognition taking 6.4 seconds completes inside the longer drain budget without accessing a real clipboard.

## Reproduce without a microphone

Use the checkout's own Cargo target, one build owner and the CUDA runtime search path. Generate the pinned Windows speech fixture as described in [speech qualification](speech-qualification.md#reproduce-locally). `TEAMY_TEST_SAPI_FIXTURES` points to the directory containing the generated `ordinary.wav`, and `TEAMY_TEST_TINYASR_PACK` points to the directory containing the two verified English files. The ignored release probes reject a different speech fixture.

~~~powershell
cargo test --locked -j1 --lib -- --test-threads=1 overlay_activation
cargo test --locked -j1 --features dot,tinyasr-cpu --lib -- --test-threads=1 overlay_activation
cargo test --locked -j1 --release --features tinyasr-cpu --lib -- --test-threads=1 --ignored --nocapture measure_overlay_activation
cargo test --locked -j1 --release --features dot,tinyasr-cpu --lib -- --test-threads=1 --ignored --nocapture measure_overlay_activation
cargo test --locked -j1 --lib -- --test-threads=1 --ignored f23_slow_first_job
cargo test --locked -j1 --test gui_headless
~~~

The ordinary tests include the Windows shortcut handler without registering a global key or opening a native window, two explicit activations without a Studio frame, a packet split at the key under -3, 0 and +3 seconds of simulated UTC skew, a backdated fresh device, a continuously running peer, a very short press, a disabled launch, a Private checkbox change during activation, retention commands, expanding the Event Log timing entry, stale flush epochs, packet and sample limits, and a setup failure during a simulated full disk. An actual Windows driver or keyboard can introduce additional delay. Test those separately in an authorized, idle recording session.
