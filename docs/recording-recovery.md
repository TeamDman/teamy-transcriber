# Recover speech after a save failure

**Keep the process that captured the audio open.** On Windows, error 112 means the destination ran out of space. Free space outside Transcriber on the affected drive. Audio and transcripts can be on different drives. Avoid moving, editing or deleting pending files while the app owns them.

## Choose the recovery action

In Studio, use **Live → Review recovery** or open **Recordings**. Choose **Regular** or **Private**. Each has its own queue. Select the short recording ID to see available text, IPA and local diagnostics.

| What you see | What to do |
| --- | --- |
| Words or IPA ready, files pending | Restore space or access. **Flush files** saves one window. **Flush all** saves the library's pending work, including open or closing journals. Both work during capture. Click **Refresh** to list newly saved audio. |
| Words or IPA failed | Stop capture, let it drain, check the selected models and click **Retry missing**. Any successful sibling is reused. You may still need to flush a previous save failure. |
| WAV in memory | Keep the owner open. A displayed recording ID or prospective path alone does not prove a file exists. |
| WAV saved on the Recordings page | Click **Retry…**, choose **Words**, **Phonemes (IPA)** or both and click **Run retry** for a new local result. If the recording is already pending, Studio opens the pending item. |
| Capture paused at the limit | Resolve outstanding saves and recognition failures. Start a new capture when ready. Recovery does not start a device. |

Stopping capture drains accepted windows. The recovery queue belongs to Studio or to the resident daemon, so stopping the session does not discard it. Studio waits for active work and warns before exiting with unsaved items. A daemon with pending work declines a normal stop. A crash, forced termination or restart loses memory-only data and write checkpoints. A one-shot CLI can make a final save attempt but cannot keep its RAM alive after it exits.

### Earlier versions

Older live builds could fail before inference when they could not prepare a WAV, or after inference when saving clip events or `phones.json`. They could also suppress the final display event when writing the transcript failed. “Retained” meant the cleanup path kept a recording. It did not guarantee a complete WAV, a saved result or an in-memory retry handle.

If the original app is still running, preserve any visible text and leave pending files in place. A later build cannot attach to an older process's lost buffers. Once a valid source is available, use **Retry…** on the saved recording. Failed derivatives and a torn event tail after the acquisition receipts do not, by themselves, prevent recognition. An incomplete or missing source cannot be reconstructed from its ID.

## Command line

Run status first. In the following PowerShell examples, set `$id` to an ID from the selected library. Each action is independent.

~~~powershell
teamy-transcriber --output-format json recording recovery
teamy-transcriber recording recovery --flush
teamy-transcriber recording recovery --flush --id $id
teamy-transcriber recording recovery --retry $id
teamy-transcriber recording retry $id --words --phonemes
~~~

* Use `--private` for the private library. `--hwnd` selects a specific Studio window if several are connected. Use `--daemon` alone to target the regular daemon listener directly. The default targets a connected Studio when available.
* `recording recovery` needs the original, compatible owner. Status contains IDs, recognition and save states, sizes and available actions. Speech text and audio stay out of the status report. Check `pending`, `pending_journals`, `attempt` and `issue` after every operation. A response can describe a partial success. An active journal writer also counts as pending while it synchronizes. If there is no issue and no retry or flush action, let the worker drain and check again.
* `recording retry` requires at least one stream. It also works standalone on a saved source. Without a resident owner, incomplete results cannot be flushed from RAM later. Retry only the remaining streams. A new explicit attempt gets a new ID.
* Flush and retry are local operations. They do not arm sharing, replay an utterance into live delivery, paste text or send to Dot. The original opt-in for live speech remains separate. Private files stay in the private library and are unencrypted.

## What gets written

A live window owns its native mono samples before the capture queue hands it off. Words and IPA consume a 16 kHz in-memory view. The screen can display either result before any save finishes. A save failure does not by itself request another model run.

* **Flush** keeps the original UUID, utterance sequence and transcript destination across rotation. Pending journal writes proceed in order. Saving one item can first finish earlier rows of that journal. The writer compares the bytes already present with the expected prefix and appends only a missing suffix. It retries synchronization even when all the bytes were already present. The detailed writer checkpoints one event at a time so a receipt for an earlier utterance can land between a gap and the next spoken line. A changed, linked or replaced target, or an incomplete line from another writer, can require user intervention. The recovery writer refuses to overwrite unknown bytes.
* Audio, normalized WAVs, clip events, the manifest and phone output have separate save checkpoints. Recording and transcript retention settings still apply. If recording retention is off, an incomplete window can temporarily have a recovery WAV. Successful cleanup removes only its own verified files. An interrupted capture can retain its source for manual recovery.
* **Retry missing** runs the current model for each missing stream only. Newly recognized content for a journaled window goes to a separate supplemental pair in the original folder, or a `.recovered-<id>.txt` sibling of an explicit file. It never rewrites an already published utterance or typed appendix.
* **Retry a saved recording** accepts a verified, finalized microphone or playback source in the selected library. It requires the original native mono float WAV of at most 30 seconds at the path in the matching acquisition record. It rejects redirected and linked inputs. Successful streams create `recovery-<attempt>-words.json` and/or `recovery-<attempt>-phonemes.json` in that recording's directory. They include the recording ID, attempt, request time and source checksum. Existing audio, edits, journals and phone files are unchanged.

### Synced folders on Windows

History, recording validation and paired journal appends recognize Windows Cloud Files (including OneDrive), legacy OneDrive and File Placeholder tags. The metadata query opens the entry without following redirections. Unknown reparse tags, symlinks and junctions fail the recording checks. The journal writer still checks link count and file identity. An unavailable cloud provider can still fail a real read or write. Restore access and use **Flush** while the original Studio or daemon still holds the pending data.

## Memory and failure limits

Per library, capture requests a stop at 96 pending windows, 64 MiB of native PCM or 32 journal owners. The hard limits are 128 windows, 128 MiB of native PCM and 40 journal owners, leaving room for already accepted tails. Each window is bounded to 30 seconds at up to 192 kHz. The serialized word and IPA result limits are 256 KiB and 128 KiB per window respectively, each with at most 128 entries. Models, intermediate buffers, UI history and I/O buffers use additional memory.

Each native device queue is limited to 4,096 packets or 2,097,152 samples, requesting stop at three quarters of either limit. At a hard limit, a device overrun or a disconnected producer, the app reports the interruption and drains accepted work where possible. Samples never admitted to the queue cannot be recovered.

The recovery guarantee is scoped to the owning process and unchanged destinations. Power loss, external file modification, forced exit and hardware failure are outside it. After a restart use **History** for saved text and **Recordings** for saved sources.

## Developer verification

Use synthetic fixtures only. The default recovery tests simulate error 112 at individual write checkpoints in a temporary library. They do not exhaust a disk. The headless CPU test additionally needs the pinned English pack in `TEAMY_TEST_TINYASR_PACK` and the generated, hash-checked `ordinary.wav` under `TEAMY_TEST_SAPI_FIXTURES`.

~~~powershell
cargo test --locked --lib recovery
cargo test --locked --features dot,tinyasr-cpu --lib headless_retry_missing -- --ignored --test-threads=1
~~~

For Standalone use `--features tinyasr-cpu`. The test automatically skips the Dot queue assertion in this profile. The headless check clicks **Retry missing** and **Flush all** on a synthetic recording. It lets the detailed journal succeed while the plain file advances only partway and WAV finalization fails twice. It checks that the same text stays visible, the same recognition result is reused, the outbox stays empty, and the final samples and both transcript projections match. It then exercises a separate explicit retry of the saved source. The pinned 16 kHz fixture has 92,240 samples. The check compares all of them, including the final partial buffer.

An additional opt-in hardware check, `native_words_and_ipa_remain_available_when_the_only_writes_fail`, needs the same synthetic speech and prepared folders in `TEAMY_TEST_WHISPER_PACK` and `TEAMY_TEST_PHONE_PACK`. Run it only with the GPU free and the installed recorder idle. It uses the native engines on generated packets and shuts down their owner before flushing.
