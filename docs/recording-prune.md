# Review short captures

Open **Recordings → Prune** beside **Clear all**. Choose a duration and select **Preview**. The initial threshold is 120 ms. The comparison is strict, so a 120 ms recording does not qualify at that threshold. The preview shows counts, total candidate bytes, protected items and the number containing sound. The list and CLI `sample` contain up to 32 eligible IDs with duration, source, sound flag and size. The action applies to **all** eligible recordings, including any beyond the sample. Scans run off the UI thread and can be cancelled. A preview does not move files.

The default selection accepts only finite, exactly zero samples. **Include non-silent audio** broadens this to short, untranscribed captures. Even a 30 ms file may contain speech. Listen and decide whether the expanded selection is appropriate. There is no automatic duration purge.

Confirm **Move … to quarantine** to remove the reviewed captures from the browser. The same-volume move keeps their bytes on disk. **Restore this batch** reverses the move. A later preview offers **Recover an earlier quarantine batch**, including after an interrupted move. Regular and Private have independent previews and quarantine folders.

## CLI

```powershell
teamy-transcriber --output-format json recording prune --below-ms 120 --dry-run
teamy-transcriber --output-format json recording prune --below-ms 120 --private
```

Omitting `--dry-run` is also read-only unless `--quarantine` or `--restore` is supplied. Thresholds are 1–60000 ms. For the broader selection add `--include-untranscribed` at both preview and confirmation. Use the exact regular or private scope on every command. Only one library is read per invocation.

```powershell
# After reviewing the regular-library preview, substitute the actual IDs.
teamy-transcriber recording prune --below-ms 120 --quarantine 'PREVIEW_ID'
teamy-transcriber recording prune --restore 'BATCH_ID'
```

The preview ID binds the library, scope, threshold, inclusion choice and sorted candidate fingerprints. Confirmation recomputes the selection. A stale selection requires a fresh preview. The mover checks each item again around the rename, skips busy or conflicting items and never overwrites a restored recording. Cancellation stops remaining work. Review `moved`, `skipped`, `cancelled` and `batch_id`. The next preview includes `available_batches`. Quarantine lives under the selected library's own `recording-quarantine/<batch-id>` directory. Keep its receipt file for recovery. No external media, transcript directory, model cache or shared backup is a target.

## Why an item is protected

An eligible directory contains exactly one app-owned microphone or playback WAV under `source`, plus matching `manifest.json` and `events.ndjson`. The recording must be saved with only the ordered create, start and save events. Missing, incomplete, active, failed, pending, edited, imported, planned, transcribed, linked, redirected, malformed or extra artifacts are excluded. Checks require a valid mono float32 native WAV layout. The preview must read the short candidate samples locally to distinguish zero from nonzero. It returns counts and IDs, never sample values or transcript text.

## Capture safeguards

The recording lifecycle is per finalized window. Input callback packets become separate windows only at a detected pause, a duration limit, a flush or a gap of at least 50 ms. The older clock could jump between a callback-based time origin and a wall-clock fallback. The regression fixture reproduces 10, 30, 50 and 110 ms fragments with 480-frame packets at 48 kHz. The current clock uses the capture timeline and checks large jumps against elapsed wall time. Genuine gaps still split windows.

The capture path suppresses only all-zero microphone tails of at most 120 ms. One nonzero sample preserves a short window. A new saved window has a pending marker until successful processing. Pending work stays with the [recovery owner](recording-recovery.md). Only successfully written files survive a process exit. A file timestamp alone cannot establish the original driver behavior, whether a recording is empty, or whether it is safe to move.
