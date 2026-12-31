# Speech models

## Pick an engine

The choice applies to **words**. Both engines currently run in English. TinyASR uses the CPU. Native Whisper and the optional PhoneticXeus recognizer use CUDA. Choose **Words** for CPU inference without phonemes. **Words + IPA** runs both recognizers against the same finalized audio. **Phonemes** can run without initializing a word model. Never infer IPA from spellings or a replaceable draft.

A new install or an existing installation without a `speech-model.json` keeps the original Whisper selection rules. A missing, unsupported or invalid model gives a diagnostic. It cannot silently substitute another engine. Both Standalone and Dot use the same settings, inference code and consent rules.

1. For an opt-in build use `.\tools\build-cuda-native.ps1 -BuildProfile Standalone -TinyAsr` or choose `-BuildProfile Dot` for an existing personal build. The Cargo feature is `tinyasr-cpu`. The ordinary build omits it. The combined Windows application continues to need the CUDA toolchain and staged runtime DLLs.
2. When you intend to install, `.\update.ps1 -TinyAsr` retains the current installation profile through Auto, or selects Standalone on first install. An ordinary Auto update detects both capabilities in the installed CTMP catalogue. An explicit build profile without `-TinyAsr` builds that profile without the CPU feature. Old executables with unreadable catalogues require an explicit profile. Never replace the recorder during active capture.
3. Use **Settings → Word model → Change model**. Pick the engine, package folder and device, then **Check**. An edit invalidates the check. **Use for new sessions** becomes available after validation while stopped. **Refresh** reads the current settings. Selecting a model cannot start capture, paste text or enable sharing.

### TinyASR data

The multilingual en-ru-uk package supplies English INT4 recognition. The second file contains the matching Silero detector. Download these two data files from [TelegramMessenger/TinyASR at the tested revision](https://huggingface.co/TelegramMessenger/TinyASR/tree/0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239). Leave them compressed. No Python model code, remote-code flag, tokenizer download, repository clone or Git LFS placeholder is needed.

~~~powershell
$revision = '0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239'
hf download TelegramMessenger/TinyASR models/en-ru-uk.tzf.gz models/silero_vad.onnx.gz --revision $revision --local-dir .\asr
teamy-transcriber --output-format json model speech
teamy-transcriber model speech --engine tinyasr --model-dir .\asr\models --device cpu --language en --revision $revision
# Only add --save to make the checked package the default for later jobs.
teamy-transcriber model speech --engine tinyasr --model-dir .\asr\models --device cpu --language en --revision $revision --save
~~~

| File | Compressed bytes | SHA-256 |
|---|---:|---|
| `en-ru-uk.tzf.gz` | 33,400,935 | `5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53` |
| `silero_vad.onnx.gz` | 1,936,861 | `4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13` |

Inspection checks lengths and hashes. Model loading also bounds decompression and verifies both expanded hashes before parsing. Expanded sizes are 38,257,705 and 2,204,103 bytes. The optional rlib contains reviewed code from [dkaraush/tinyasr](https://github.com/dkaraush/tinyasr/tree/c2e03f26442ab2e4b9e14c3919a85eede2f86d84) plus a marked local adapter. The pinned Git source and model release declare Apache-2.0. The earlier crates.io release differs. [The maintainer confirmed contributor agreement and closed the relicensing question on December 31, 2026](https://github.com/dkaraush/tinyasr/issues/143#issuecomment-8264265194). Review [provenance](../vendor/tinyasr/PROVENANCE.md) before distributing this snapshot. The ordinary build requires no adjacent TinyASR repository, upstream build scripts, model files or new mandatory dependency.

### Native Whisper and the small model

The native CUDA backend transcribed the synthetic corpus with both dimensional layouts on an RTX 4090. The packaged CLI and the resident workflow example both ran successfully. See the [local speed, memory and error comparison](speech-qualification.md#local-whisper-comparison). Use the **multilingual** `openai/whisper-small` package with its own tokenizer, generation configuration, model configuration and weights. The small.en monolingual variant and arbitrary conversions were not qualified.

| Input | small | large-v3 |
|---|---:|---:|
| Mel bins | 80 | 128 |
| Width | 768 | 1,280 |
| Encoder and decoder layers each | 12 | 32 |
| Heads per layer | 12 | 20 |
| Vocabulary | 51,865 | 51,866 |
| Audio and text positions | 1,500 / 448 | 1,500 / 448 |

`native/src/lib.rs` validates 64-wide heads, allowed mel counts, layer limits and context dimensions. `src/native_whisper` prepares and validates package-specific tensors, tokenizer, token IDs and generation settings. No changes to CUDA kernels were required to accept small. The optional speech detector used by Whisper is a separate prepared asset. Without it use fixed windows. To install it into an existing prepared model use `model prepare-vad --model-dir … --source-weights …` with compatible 16 kHz Silero FP32 safetensors.

~~~powershell
$small = '973afd24965f72e36ca33b3055d56a652f456b4d'
hf download openai/whisper-small model.safetensors config.json generation_config.json tokenizer.json --revision $small --local-dir .\small-source
# This existing command updates the legacy Whisper choice. Use a fresh output folder.
teamy-transcriber model prepare --source-dir .\small-source --output-dir .\small-package
teamy-transcriber model speech --engine whisper --model-dir .\small-package --device auto --revision $small
teamy-transcriber transcribe .\example.wav --engine whisper --model-dir .\small-package
~~~

Preparation retains a known snapshot revision. A manually downloaded small package can be identified from four exact hashes. Its tested `model.safetensors` is 966,995,080 bytes with SHA-256 `1d7734884874f1a1513ed9aa760a4f8e97aaa02fd6d93a3a85d27b2ae9ca596b`. Other local Whisper packages can have unknown revisions. A folder name or dimensions alone cannot establish identity. The snapshot revision describes lineage. Arbitrary local files require separate integrity checks. Keep packages immutable and choose a fresh directory for a replacement.

## Defaults, explicit jobs and ownership

`model speech` returns both engines with build support, availability, package, model revision, source revision where applicable, folder, device, language, VAD presence and any validation error. `model show` and `doctor` also read the selection. A check verifies files and configuration without initializing CUDA. A successful check does not prove a GPU can allocate the model. `--device cpu` belongs to TinyASR. Whisper takes `auto` or `cuda:<ordinal>`. Auto follows the existing Whisper settings.

Only an explicit save updates schema version 1 of the app-owned `speech-model.json`. It remembers a folder for each engine. Use `--engine whisper --model-dir <folder> --save` to return to a different prepared package. A known, saved Whisper revision must still match. An older build with no TinyASR support can still inspect the choice and select Whisper. A separate process can save a future preference while recording. The live session keeps its own selection until the last final result drains.

~~~powershell
# Explicit examples, independent of the default
teamy-transcriber --output-format json transcribe .\example.wav --engine tinyasr --model-dir .\asr\models
# Use the recording ID returned by recording create.
teamy-transcriber recording transcribe $recordingId --engine whisper --model-dir .\small-package
teamy-transcriber daemon status
~~~

`--engine` overrides a job or a live session. A legacy `--model-dir` without an engine continues to select Whisper for that invocation. The same option works for `listen`, `microphone transcribe`, `playback transcribe` and `transcript live`. Starting any live command captures its selected devices. `--max-decode-tokens` and `--no-vad` are Whisper-only. The legacy Vulkan application is also Whisper-only. The CTMP v3 catalogue exposes `model speech` as a read or an explicit selection write. The TinyASR build adds `model compare`. The existing `listen` and `transcribe` operations share the domain model choice with the CLI.

* Each app home coordinates one resident word engine. Studio normally hosts the scheduler. CLI and CTMP jobs use the same host, and matching TinyASR sessions share immutable weights. VAD state, drafts and final decoding belong to individual sources. A request for a different engine, package or device returns a busy error until the last live session drains.
* An attached Studio or playback CLI can connect to a separate local daemon. The client performs endpoint detection and submits a regular window's ID and bounded mono 16 kHz PCM over a connection-scoped reservation on local IPC. The client owns persistence. The recognizer can finish with no writable recording directory. No additional IPC method opens a device or accepts an arbitrary audio path. This path returns final phrases only. The separate TinyASR client loads the small detector, keeping the INT4 recognizer on the host. The live view explains this state. Private windows never go through that regular-store route. A regular session releases an idle local cache before attaching to a registered host. The client waits for a release acknowledgement on normal exit. Stop interrupts a pending reservation and allows up to five seconds to drain responses from already submitted windows. If the daemon remains blocked, accepted audio stays with the [recovery owner](recording-recovery.md) while it remains open. A one-shot process cannot keep its memory after exit.
* Direct operations, including `--no-daemon`, use the app-home lock as well. If a separate owner is busy, finish the active session or explicitly unload idle models in Studio. A crash releases the kernel lock. An older daemon without model selection must finish before the updated application can take over.
* An invalid replacement leaves the working model available. When moving between two native CUDA packages, the host preflights the replacement, releases old weights and attempts to restore the former configuration if initialization fails. If restoration also fails it reports both failures. A CUDA device loss can require manual recovery. No default is overwritten as part of a job.
* `daemon status` distinguishes resident word engines, phone weights, device bytes, live leases, local window streams and the backlog. Idle unloading frees weights without changing the saved selection.

## Drafts, speech boundaries and timing

TinyASR uses 512-sample Silero frames at 16 kHz. An ordinary utterance ends after 320 ms of quiet. A brief tail with only one or two confirmed frames gets 480 ms to continue, then finalizes. Only unconfirmed activity can expire as noise. A forced flush or maximum window can end either earlier. Studio retains the native input and prepares 16 kHz recognition samples in memory. Each draft stream has 320 ms of pre-roll, a nonblocking queue of 16 blocks (512 ms) and bounded decoder input. Overload clears the draft through the next boundary. It never splices a dropped block into a later draft. The full in-memory window is decoded independently for the final. Only a final can become a journal entry, typed-document input or explicitly shared message. The partial line in Live and the dictation preview stays separate from typed appendices, clipboard, journals and delivery. A reset or paragraph replacement belongs to its own speech session.

`transcribe` reports word-level `segments` for TinyASR. Start and end are milliseconds from the start of the file. Prepared-recording chunks include `words` in clip-relative milliseconds with a `join` flag. Saved raw transcript provenance keeps the engine, language, known revisions and word offsets. Resuming existing work preserves its original model metadata. A no-speech result contains no invented word or phoneme.

## Compare two decoding strategies

~~~powershell
teamy-transcriber --output-format json model compare --audio .\example.wav --model-dir .\asr\models
teamy-transcriber --output-format json model compare --audio .\example.wav --model-dir .\asr\models --glossary 'Teamy,Rust,GitHub'
~~~

Use a mono 16 kHz WAV up to 90 seconds and 6,000,000 bytes. `preview_text` is the incremental, unflushed hypothesis over at most the first 30 seconds. `streaming_text` is the upstream streaming session after flush. `final_text` is a separate unprompted file decode. `transcribe` also applies production VAD and can differ. The optional glossary affects full-context streaming re-decodes only. It is diagnostic and never saved. The timing fields distinguish audio time fed from time spent computing. See [synthetic qualification](speech-qualification.md) for the command, results, model limits and future correction options.
