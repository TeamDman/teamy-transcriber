# English CPU qualification

This run used the opt-in Windows build, an AMD Ryzen 9 5950X (16 cores), the pinned [INT4 model and VAD](speech-models.md) and synthetic speech only. Windows SAPI generated mono, 16 kHz, 16-bit WAVs using Microsoft David Desktop. No microphone, cloud service, installed settings or user recordings participated. There was other work on the desktop, so these are observations under load.

## Reproduce locally

In PowerShell 7, set `$model` to the folder containing the two checked gzip files. Use an empty destination and an isolated checkout-specific Cargo target. Keep the CUDA runtime DLLs available for the combined Windows executable. The measurement command starts its own processes with isolated data directories and daemon use disabled. It does not select a production default.

```powershell
.\tools\build-cuda-native.ps1 -BuildProfile Standalone -TinyAsr
$exe = Join-Path $env:CARGO_TARGET_DIR 'release\teamy-transcriber.exe'
$trial = Join-Path $env:CARGO_TARGET_DIR ("tmp\speech-" + [guid]::NewGuid())
.\tools\measure-tinyasr.ps1 -Executable $exe -ModelDirectory $model -OutputDirectory $trial -Runs 3

$env:TEAMY_TEST_TINYASR_PACK = $model
$env:TEAMY_TEST_SAPI_FIXTURES = Join-Path $trial 'speech'
cargo test --locked -j1 --features tinyasr-cpu --lib -- --ignored --nocapture --test-threads=1 speech::preview::tests::paced_soak
cargo test --locked -j1 --features tinyasr-cpu --lib -- --ignored --nocapture --test-threads=1 paced_studio_cpu_soak
```

The script records every decoded result plus the WAV and executable hashes, timing, voice, memory and word counts in `results.json` and companion JSON files. The longer tests require the recorded ordinary fixture hash. A different SAPI voice or version can be used for a new evaluation, but the comparative tests intentionally reject mismatched audio. These paced tests run for about eleven minutes in total. The optional variables `TEAMY_TEST_SOAK_ROUNDS` and `TEAMY_TEST_LIVE_ROUNDS` control repeats.

## Results for the generated phrases

Each cell is the number of word edits against the reference. The script lowercases English tokens, preserves internal apostrophes, ignores punctuation and computes Levenshtein distance. The five inputs ran three times each, with identical error counts in each repetition. The totals count each distinct phrase once. The tested Standalone + TinyASR package had SHA-256 `ace5b9c05e0cd747dbe80c8b719ee6daa944af3eb06ddf1f91dc6812e4bb468e`. An earlier release run returned identical text with a batch median of 937 ms. The timing variation matters when comparing machines.

| Input | Audio | Words | Draft | Flushed | Flushed + glossary | File | Batch + VAD | Batch wall, median |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Ordinary sentences | 5.77 s | 17 | 0 | 0 | 0 | 0 | 0 | 941 ms |
| Code and names | 8.13 s | 19 | 2 | 1 | 0 | 1 | 1 | 852 ms |
| Near-sounding words | 6.53 s | 17 | 1 | 0 | 0 | 0 | 0 | 972 ms |
| Two sentences with a pause | 8.61 s | 16 | 1 | 1 | 1 | 1 | 0 | 778 ms |
| Seeded low-level noise | 3.00 s | 0 | 0 | 0 | 0 | 0 | 0 | 710 ms |
| **Word edits** | | **69** | **4** | **2** | **1** | **2** | **1** | |

- **Draft** is the last unflushed, incremental greedy hypothesis. It made four errors (5.80%) and differed from the independent file decode by three word edits. The first nonempty update followed 800 ms of input on each spoken phrase. The four phrases produced 15, 22, 17 and 16 draft updates respectively. An unfinished last word can still change.
- **Flushed** runs the upstream streaming session including full-context re-decodes. During that separate streaming pass, 3, 8–9, 6 and 6 updates respectively revised earlier text. The count varied by one on the technical phrase even though the final words stayed the same. The two remaining errors (2.90%) included “Timi” for “Teamy.” Adding `Teamy,Rust,PowerShell,GitHub,CUDA,JSON` corrected this name without replacing “Timmy,” “rusty,” “Jason” or “shell” in the distractor. One sentence cannot establish a general false insertion rate. The script verifies the glossary left drafts and raw file text unchanged.
- **File** is the unprompted whole-file decode. It made two errors. **Batch** uses Transcriber's production `transcribe` endpointing. The pause error “copying” disappeared with VAD. The remaining error was “Time” for “Teamy” (1/69, 1.45%). Every noise trial returned no speech with zero word segments. WER on an empty reference is undefined.

Across the 12 spoken invocations of the packaged release, batch median wall time was 857 ms and p95 was 1,169 ms, including process startup. Median process CPU time was 828 ms. Maximum observed peak working set was 270.2 MiB and maximum sampled private memory was 348.7 MiB. The harness polls process metrics at 20 ms intervals. In separate comparison invocations the median package load was 321 ms. Median pure decode times were 174 ms for incremental previews, 1,281 ms for the more expensive upstream streaming session and 193 ms for the file decode. All percentiles use nearest rank.

## Resident and cold recording jobs

The workflow example ran the ordinary sentence five times, then the noise file five times, in each mode. Both modes returned the complete expected sentence for every spoken job and no transcript for every noise job. The first speech job includes the initial load in both modes. The following ranges measure the four subsequent transcription calls, including segmentation and persistence. Whole-process times also include startup, recording preparation and speech export.

| Model lifetime | First speech | Subsequent speech | All ten jobs | Process CPU |
| --- | ---: | ---: | ---: | ---: |
| Resident | 699 ms | 322–364 ms | 2.61 s | 2.20 s |
| Reload for each job | 674 ms | 629–684 ms | 5.49 s | 5.16 s |

These are two single-process trials of the same release executable. A cold job reloads the recognizer within its process. The filesystem cache can remain warm. This measures the benefit of reusing the recognizer on this corpus. It does not predict the latency of a microphone callback.

Use the generated `$trial` directory above with fresh output folders. The optional final argument of `workflow_bench` selects the engine explicitly. Omitting it keeps Whisper.

~~~powershell
$corpus = Join-Path $trial 'corpus.json'
$inputs = @((Join-Path $trial 'speech\ordinary.wav'), (Join-Path $trial 'speech\noise.wav'))
[IO.File]::WriteAllText($corpus, (ConvertTo-Json -InputObject $inputs -Compress))
foreach ($mode in 'resident', 'cold') {
    $store = Join-Path $trial $mode
    cargo run --locked -j1 --release --features tinyasr-cpu --example workflow_bench -- $model $corpus $store 5 $mode tinyasr
    if ($LASTEXITCODE) { throw "Workflow benchmark failed for $mode" }
}
~~~

## Sustained live input

The paced tests exercise the [slow-device concern](https://github.com/dkaraush/tinyasr/issues/72) using the Rust test profile (unoptimized app, TinyASR at optimization level 3), a below-normal priority process and synthetic callbacks. They are distinct from the release file trials. Memory is for the whole test process. CPU percentages below divide total process CPU time by wall time, where 100% corresponds to one fully busy core.

| Test | Audio | Observations | Peak working set | CPU |
| --- | ---: | --- | ---: | ---: |
| Incremental preview | 288.25 s | 789 updates, no shed blocks, observed peak 12/16, first update 831–832 ms | 264.1 MiB | 6.1% |
| Studio with shared resident, VAD, drafts, storage and final drain (earlier run) | 325.44 s | 48 repeats, 528 drafts, 96 finalized windows, 816 words, 48 final anchor hits, no failures | 265.1 MiB | 13.5% |

The Studio test feeds 20 ms packets at real speed, padding the phrase with a second of quiet. Latency runs from enqueue to final output, excluding time waiting for end-of-speech. Both trials measured every window, recognized all 48 sentence endings and left no synthetic recordings after the successful drain.

| Studio trial | Max queued windows | Latency median | p95 | Maximum | Peak private memory |
| --- | ---: | ---: | ---: | ---: | ---: |
| Earlier run | 1 | 287 ms | 380 ms | 398 ms | 340.7 MiB |
| Repeat during concurrent compilation | 2 | 362 ms | 2,300 ms | 5,078 ms | 332.8 MiB |

The repeat processed the same 325.44 seconds of generated audio with 504 draft updates, 96 finalized windows, 816 words and no failed windows. The test process used 56.14 CPU seconds over 361.23 elapsed seconds (15.5% of one core), with a peak working set of 265.7 MiB. The last three 10-second working set samples were 244.7, 242.5 and 247.4 MiB. Under this load the synthetic producer itself ran as much as 2,256 ms late. The difference in tail latency reflects the whole test environment and cannot be attributed solely to the recognizer. A five-minute run does not establish an all-day memory bound.

## Local Whisper comparison

The same release build of `workflow_bench` ran on the Ryzen 9 5950X and an NVIDIA GeForce RTX 4090. The ordinary, technical, distractor, pause and noise files each ran three times consecutively. Each engine had a fresh process and reused its own resident model across the fifteen jobs. The processes ran one at a time. Both Whisper packages used identical Silero speech detector data (SHA-256 `19e0772ed95376955f10fe346d7df997a4406db17a81da60915b0d7c4fb05ea5`). TinyASR used its own packaged VAD.

| Word recognizer | First spoken job | Warm median | All 15 jobs | Process CPU time | Peak working set | Peak sampled dedicated GPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| TinyASR CPU INT4 | 637 ms | 299 ms | 4.68 s | 3.72 s | 258.6 MiB | 0 MiB |
| Whisper small CUDA | 1,676 ms | 102 ms | 3.59 s | 3.03 s | 1,370.3 MiB | 1,670.2 MiB |
| Whisper large-v3 CUDA | 5,475 ms | 270 ms | 9.26 s | 8.95 s | 3,494.6 MiB | 7,468.2 MiB |

The first speech job includes loading. The warm median uses the next eleven spoken jobs, excluding noise. These two columns measure `transcribe_ms`. The full process total includes import, preparation, final recognition, persistence, export and process startup. Windows GPU Process Memory counters for the measured PID were sampled at roughly 50 ms intervals. A zero indicates no observed dedicated allocation. Peak sampling can miss short allocations. Other builds were active, and file cache warmth and the input order can affect these timings.

Each engine made **one error in 69 reference words** (1.45%) with the same score in every repetition. All three missed “Teamy.” TinyASR returned “Time,” small returned “Timmy” and large-v3 returned “Teami.” Every noise trial was classified as no speech. These few sentences do not establish equal accuracy. On this machine, small delivered the fastest warm results on this input. TinyASR had the lowest initial latency and used no observed GPU memory for words.

For a repeat, set `$smallPackage` and `$largePackage` to separate prepared Whisper folders. The first command below adds the same detector as large-v3 to a fresh small test package. Skip that command if the detector is already present. Leave the original downloads untouched. Use the generated speech directory from the earlier example. Run only when no other process is using the GPU for inference or gaming.

~~~powershell
teamy-transcriber model prepare-vad --model-dir $smallPackage --source-weights (Join-Path $largePackage 'vad\silero.safetensors')
$inputs = @('ordinary','technical','distractors','pause','noise') | ForEach-Object {
    Join-Path $trial "speech\$_.wav"
}
$corpus = Join-Path $trial 'comparison.json'
[IO.File]::WriteAllText($corpus, (ConvertTo-Json -InputObject $inputs -Compress))
cargo build --release --locked -j1 --features tinyasr-cpu --example workflow_bench
$bench = Join-Path $env:CARGO_TARGET_DIR 'release\examples\workflow_bench.exe'
& $bench $model $corpus (Join-Path $trial 'int4') 3 resident tinyasr
& $bench $smallPackage $corpus (Join-Path $trial 'small') 3 resident whisper
& $bench $largePackage $corpus (Join-Path $trial 'large-v3') 3 resident whisper
~~~

## What this comparison cannot establish

A few generated sentences from a single local voice do not predict performance for an individual, accented speech or uncontrolled background conversation. In the [pinned upstream benchmark](https://github.com/dkaraush/tinyasr/blob/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/benchmark.html) ([interactive table](https://dkaraush.github.io/tinyasr/benchmark.html)) the reported English word error rates for TinyASR versus Whisper Large v3 are 7.77% versus 4.09% on FLEURS and 13.48% versus 8.50% on Common Voice 17 (400 items per model and dataset). Those are published test results, separate from the synthetic cases above. The Windows configuration, GPU scheduling, language mix and model versions can change the trade-off.

## Phonemes with CPU words

The CUDA phone model is independent of both word engines. A real Studio pipeline test used the pinned ordinary synthetic WAV as input. Both finalized windows produced words and phonemes for their own recording IDs. The resident status showed TinyASR and PhoneticXeus with Whisper unloaded. Explicit unload cleared both the model and its device byte count.

The tested PhoneticXeus package at `3a8d860fa68f8936ceb4196651221215bab9dae4` has 761 F32 tensors totaling 574,999,596 scalars across 39 retained upload arenas. A positional convolution buffer adds 8,388,608 scalars. The native resident counter measured exactly **2,333,552,816 bytes (2,225.45 MiB)** in these model buffers. `daemon status` exposes that count as `phone_device_bytes`. Windows reported a process peak of **2,652.2 MiB** of dedicated GPU memory in the combined test and **2,676.2 MiB** for the standalone `phones` command. These process measurements include overhead and temporary workspace. The combined test used the Rust test profile, and the individual CLI measurement used the release build.

To reproduce the combined check with the same generated WAV and CPU package variables as above, point `$phonePackage` to the prepared PhoneticXeus folder. This test uses CUDA and must be requested explicitly.

~~~powershell
$env:TEAMY_TEST_PHONE_PACK = $phonePackage
cargo test --locked -j1 --features tinyasr-cpu --lib -- --ignored --nocapture --test-threads=1 --exact live_microphone::synthetic_cpu::phones::tinyasr_and_cuda_phones_share_only_finalized_audio
~~~

## Future opt-in experiments

1. **Vocabulary.** Start with an explicit glossary in `model compare` on public or synthetic material. Include minimal pairs and near-sounding names that should remain unchanged. Score misses and new false insertions. The current diagnostic deliberately leaves raw file recognition and incremental previews alone.
2. **Text correction.** Keep immutable raw speech, clip or utterance ID, offsets, source, package revision and any typed appendix as separate inputs. With fresh, specific permission, pass only the selected speech text to a chosen Teamy LLM. Record a proposed version with parent ID, model, prompt revision and time. Show an aligned diff and require acceptance before export or any later sharing decision. Preserve the original even on rejection, timeout or repeated correction. Do not overwrite raw word timestamps with an edited alignment.
3. **Fine-tuning.** Obtain explicit rights and consent for a separate, minimized dataset. Do not enroll ordinary or Private sessions automatically. Remove identifiers, keep speakers and sessions disjoint across train, development and held-out sets and retain an untouched general-English test. Follow the pinned [upstream training notes](https://huggingface.co/TelegramMessenger/TinyASR/blob/0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/train/README.md) for the float checkpoint, icefall/k2, PyTorch and compatible export or quantization. The inference-only INT4 bundle is not a training checkpoint. Record license, attribution, tooling, configuration and checksums in a new package. Compare accuracy, special terms, near-silence insertions, draft revisions, end-of-speech latency, CPU and peak memory before explicitly selecting it.

No training, private-data upload or automated text correction is part of this change.
