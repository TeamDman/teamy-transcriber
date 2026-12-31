# teamy-transcriber

Local microphone and Windows playback transcription with native Whisper or optional TinyASR words. PhoneticXeus adds IPA independently on CUDA.

## Install

On Windows, you'll need PowerShell 7, an NVIDIA GPU, the CUDA Toolkit, Rust with the Visual Studio C++ Build Tools, and the Hugging Face CLI (`hf`).

A single Transcriber checkout is enough. Cargo fetches Cloud Terrastodon and the optional Teamy Codex bridge protocol from pinned public Git revisions. The installer uses the same Cloud Terrastodon revision for CTMP packaging. Cargo can fetch optional Git sources when resolving the lockfile, so allow access to GitHub and crates.io on the first build.

Run these commands from this repository. The installer places one executable in Cargo's bin directory, which must be on `PATH`. PowerShell waits for CLI commands to finish. Double-click the same executable or run `teamy-transcriber gui` to open Studio; Studio releases a console created just for it at startup, though Windows may briefly show one on double-click.

~~~powershell
./update.ps1 # Build and install teamy-transcriber and stage the CUDA DLLs beside it.
hf download TeamDman/teamy-transcriber-whisper-large-v3 --revision ca74fe211e39bcb869ae19204c39b7b4a2967107
teamy-transcriber model prepare
hf download changelinglab/PhoneticXeus model.safetensors config.json ipa_vocab.json --revision 3a8d860fa68f8936ceb4196651221215bab9dae4 --local-dir ./phone-model
teamy-transcriber model prepare-phones --source-dir ./phone-model
~~~

### Choose a build profile

Run `.\update.ps1` on a new work machine for **Standalone**. This includes Studio, local transcription and the CTMP provider. It leaves out the Dot protocol, Broker SDK, connection and sharing controls, delivery queue and `dot-bridge` commands. You don't need Teamy Codex, Teamy Broker or a Dot account for this build. Code signing is optional and separately requires Teamy Broker.

On later updates, `Auto` reads the installed executable’s embedded CTMP command list in the selected Cargo install root and keeps its profile. It never launches the old executable to detect the profile. If an older or unpackaged binary has no readable catalogue, choose explicitly before updating.

~~~powershell
.\update.ps1 -BuildProfile Standalone  # Work machine or explicit switch to local-only transcription
.\update.ps1 -BuildProfile Dot         # Personal installation with opt-in Dot support
.\update.ps1                          # Preserve the installed profile, or Standalone on first install
~~~

Close Studio after capture has finished before replacing the executable. Selecting a build keeps saved preferences and never grants permission to share. Both profiles still require the Windows CUDA toolchain described above.

For development, use `cargo build --locked` or `cargo build --locked --features dot`. The lower-level `tools/build-cuda-native.ps1` defaults to Standalone and accepts `-BuildProfile Dot`. To check the installed capability without connecting, run `teamy-transcriber --help` and look for `dot-bridge`.

## Choose a word recognizer

The first choice remains Whisper. For CPU words, include `-TinyAsr` on either build profile, then open **Settings → Word model → Change model**. Select **TinyASR · CPU INT4**, browse to the folder containing the two English package files, click **Check**, then **Use for new sessions** while stopped. Regular updates in Auto mode keep the installed capabilities. `-TinyAsr:$false` explicitly omits the CPU engine. Changing the build does not rewrite your saved model selection.

For a build-only check, use the executable printed by the build script. The installed command on `PATH` may still point to an older version. To install with the current profile after stopping capture and closing Studio, run `.\update.ps1 -TinyAsr`. After installing and downloading the two files in [TinyASR data](docs/speech-models.md#tinyasr-data), these commands inspect the package and override a single job.

~~~powershell
teamy-transcriber model speech
teamy-transcriber model speech --engine tinyasr --model-dir .\asr\models --device cpu
teamy-transcriber transcribe .\example.wav --engine tinyasr --model-dir .\asr\models
~~~

To make the checked package the default for future jobs, repeat the `model speech --engine tinyasr` command with the same folder and `--save`.

See [speech models](docs/speech-models.md) for the exact package files, revisions, source licensing, Whisper small, the shared model owner, performance measurements and synthetic comparison commands. TinyASR decodes English on CPU. The combined Windows application still builds against CUDA. Select **Words** to avoid loading the CUDA phoneme model.

## Dictation shortcut

In Studio, choose **Settings → Overlay only** to listen just during dictation. Set **Dictation overlay (open / finish)** on the **Hotkeys** page. The first press requests the microphone immediately. **Starting microphone…** changes to **Listening** after audio arrives. The second press ends input and finishes the accepted words. A draft may appear later than the first sound. The hotkey never arms sharing.

To distinguish an input delay from time spent loading the model or displaying the popup, expand **Dictation activation** in **Event Log** after closing. The [activation guide](docs/overlay-activation.md) explains the timings, limits and synthetic tests.

## If saving fails

Keep Studio open. Open **Live → Review recovery** or **Recordings** and choose the affected library. Words and IPA can finish while the disk is full. After freeing space, click **Flush all** to save pending audio, metadata and transcripts without running recognition again. For a failed model, stop capture and choose **Retry missing**. A saved recording also has its own **Retry…** button. These are local operations.

Memory-only work survives stopping a session in Studio or a resident daemon. It is lost when the owning process exits. The [recovery guide](docs/recording-recovery.md) explains what an older “retained” message means, the CLI commands, retry eligibility and the limits on pending audio.

## Review short recordings

Open **Recordings → Prune** to preview a single library. A duration threshold alone never selects speech by default. The preview distinguishes silent and non-silent captures, shows their sizes and excludes anything unfinished or uncertain. Confirmation quarantines the selected recordings. The [pruning guide](docs/recording-prune.md) covers CLI dry runs, exact eligibility, Private scope, restore and capture safeguards.

## Private sessions in Studio

Stop capture and select **Private**. Choose **Keep transcripts** for an incremental text journal and **Keep recordings** for retained audio. Private mode persists across restarts and uses `private/transcripts` and `private/recordings` under the app home. Switching back restores the regular transcript destination. Files are unencrypted.

After a restart, open **Recordings → Private** to play retained audio or select **Read private transcript…** to read a journal, including chunks saved before an interruption. The reader shows the saved text as a snapshot.

With capture stopped, **Plan private cleanup…** invokes `teamy-mover` from `PATH`. Review the JSON plan, copy the apply command, close Studio, and run it in PowerShell to move the planned files to the Recycle Bin. Reserve the entire private folder for this purpose; the plan stays outside that folder and includes file paths. Studio preferences, including speaker names, stay outside the cleanup scope.

Enable **Computer Audio** while stopped to set the microphone and system speaker names. Blank fields default to **Mic** and **System**. Labels apply to live text, copied text, and newly saved Studio journals.

## Commands and hotkeys

~~~powershell
❯ teamy-transcriber help list --short
teamy-transcriber.exe cache clean
teamy-transcriber.exe cache open
teamy-transcriber.exe cache show
teamy-transcriber.exe cloud-terrastodon
teamy-transcriber.exe doctor
teamy-transcriber.exe home open
teamy-transcriber.exe home show
teamy-transcriber.exe gui # ⭐
teamy-transcriber.exe model show
teamy-transcriber.exe model prepare
teamy-transcriber.exe model prepare-vad
teamy-transcriber.exe model prepare-phones
teamy-transcriber.exe microphone list
teamy-transcriber.exe microphone record
teamy-transcriber.exe microphone transcribe # ⭐
teamy-transcriber.exe playback list
teamy-transcriber.exe playback transcribe
teamy-transcriber.exe transcript live
teamy-transcriber.exe transcript merge
teamy-transcriber.exe recording clip add
teamy-transcriber.exe recording clean
teamy-transcriber.exe recording create
teamy-transcriber.exe recording export
teamy-transcriber.exe recording list
teamy-transcriber.exe recording prepare
teamy-transcriber.exe recording recovery
teamy-transcriber.exe recording retry
teamy-transcriber.exe recording show
teamy-transcriber.exe recording transcribe
teamy-transcriber.exe transcribe
teamy-transcriber.exe verify speech vctk-p230-385
teamy-transcriber.exe phones
~~~
~~~hs
~
❯ teamy-transcriber.exe gui --help
teamy-transcriber.exe gui

Open Studio or run an isolated headless check.

USAGE:
    teamy-transcriber.exe gui [--headless] [--screenshots <folder>] [--preview-theme <mode>] [--no-capture] [--legacy-vulkan]
~~~

### Background GUI checks

From an existing terminal, run `teamy-transcriber --output-format json gui --headless`
or use `cargo test --locked --test gui_headless` in the checkout. On Windows,
background launchers should use `CREATE_NO_WINDOW` to suppress a separate console.

The check renders the real Live view and unverified sharing checkbox into
a virtual egui viewport with bundled fonts. It feeds a synthetic completed
recording, attempts the disabled sharing control, toggles Show IPA, resizes
and clicks New document. It reports the observed display and document state,
then exits. A failed check exits nonzero. No Studio settings, real recordings,
native window, GPU context, clipboard, tray, hotkeys or Dot connection are used.
The default check reports semantic state. For a visual comparison use
`teamy-transcriber gui --headless --screenshots <new-folder>`. The CPU renderer
writes synthetic Hotkeys, Event Log, Settings, Live, appendix, paired session, History,
dictation and editor PNGs at 100% and 150% scale. The starting and listening
overlays also render at 125% for fractional Windows scaling. Existing screenshots
are never replaced.
Add `--preview-theme system-light` or `--preview-theme system-dark`
(the default) to simulate the OS appearance. Use `--preview-theme light` or
`--preview-theme dark` to test an override against the opposite OS appearance.
These options work only with headless screenshots and leave saved settings alone.
These are virtual layouts. Native window focus and hotkeys require a separate
interactive check.

Ordinary `gui` and `gui --no-capture` open a native window. Hiding a native
window for a frame can still interrupt the foreground app. The legacy Vulkan
backend cannot be combined with `--headless`. Reserve the ignored native
[Windows runtime test](native/README.md) and `window_icon` GDI test for
an interactive desktop. The PE subsystem test only reads the executable.


### Transcribe files

```powershell
teamy-transcriber transcribe "interview.wav"
teamy-transcriber transcribe "interview.wav" "screen recording.mp4"
teamy-transcriber transcribe --resume <recording-id> --output "recovered.txt"
```

One file still prints the transcript to standard output; add `--output` if you
also want a file. A batch keeps one model resident and writes one sidecar beside
each input, such as `interview.wav.transcript.txt`. It prints the output paths
instead of concatenating the transcripts. Existing files are never replaced.
The batch stops at the first processing failure: earlier sidecars remain, the
failed recording is retained for `--resume` if it was created, and later files
are not started. Pass only the remaining files on the next invocation. If just
one input remains, supply an explicit output path to save its sidecar.

Use `--help` after a subcommand for its options. To select a microphone, pass `--device-id` with an ID from `microphone list`.

While the Windows GUI is running, `Ctrl+Shift+Space` starts or stops microphone capture. The shortcut is enabled by default. Toggle it with `HOTKEY ON/OFF` in the window or from the tray menu.

## Transcribe a call in one terminal

~~~powershell
teamy-transcriber transcript live words-and-phonemes
~~~

The command captures the default Windows microphone and playback device in one process. Both sources share the selected word model and the phoneme model. As recognition finishes, each entry prints its UTC capture time and a `Mic` or `Playback` label.

If Discord uses another output, run `teamy-transcriber playback list` and pass its ID with `--playback-device-id`. Use `microphone list` and `--mic-device-id` to select a microphone. Playback captures all audio routed to the selected Windows output device.

Add `--transcript-file call.jsonl` to save a timestamped JSON Lines transcript. Choose a fresh filename for each call. Press `Ctrl+C` to stop both captures and finish processing queued audio.

## Transcribe each source separately

Open three PowerShell terminals in the same working directory. In the first two, start microphone and playback transcription.

~~~powershell
# Terminal 1
teamy-transcriber microphone transcribe --transcript-file mic.jsonl

# Terminal 2
teamy-transcriber playback transcribe --transcript-file playback.jsonl
~~~

Each command prints live text and writes recognized entries to its own new JSON Lines file. Choose fresh filenames for each call. Playback captures all audio routed to the selected Windows output device. If Discord uses a different device from the Windows default, run `teamy-transcriber playback list` and pass its ID to `playback transcribe --device-id`.

In the third terminal, merge the entries as often as you like. The command interleaves them by UTC audio capture time, labels each entry `Mic` or `Playback`, and copies the result to the clipboard when you use `--copy`.

~~~powershell
teamy-transcriber transcript merge --mic mic.jsonl --playback playback.jsonl --copy
~~~

For the complete transcript, press `Ctrl+C` in the first two terminals, wait for them to finish processing queued audio, then run the merge again.

## PowerShell example

Add this function to `$PROFILE`, then open a new PowerShell window and run `td`. The function displays both sources and saves the transcript to a timestamped text file in Downloads. Each audio window emits IPA phonemes on `1|` first, then words on `2|`. After a chunk finishes, 10 seconds with no further transcription output triggers one `...` line. Add `--inactivity-ms 5000` to use a five-second gap.

~~~powershell
function td {
    $start = Get-Date
    $downloads = Join-Path $HOME 'Downloads'
    $file = Join-Path $downloads "transcription_$($start.ToString('yyyyMMdd_HHmmss')).txt"

    Set-Content -LiteralPath $file -Value "Start: $($start.ToString('o'))"
    Write-Host "Transcription saving to `"$file`""
    try {
        teamy-transcriber transcript live words-and-phonemes | Tee-Object -FilePath $file -Append | Out-Host
    }
    finally {
        Add-Content -LiteralPath $file -Value "End: $((Get-Date).ToString('o'))"
    }
}
~~~

## Studio controls and Cloud Terrastodon

- Changing **Computer Audio** or its device opens or closes just the playback
  stream. Microphone capture, loaded models, and the active text journal keep
  running. A playback device error is shown separately; toggle Computer Audio
  off and back on to retry.
- **Copy active transcript path** and **Open active transcript in VS Code** use
  the file the live writer successfully opened, even while browsing an older
  document. They are disabled when no live journal exists.
- The default provider build targets CTMP v3 and serves its typed catalogue with
  `--ctmp-export` and Vox with `--ctmp-serve`. The mod exposes microphone
  transcription as a stream and model inspection. The Dot profile adds
  read-only `dot-bridge status` and `dot-bridge request-share`.
  The latter queues one short-lived UI prompt
  without storing any words, granting consent, or starting capture. The
  provider and Studio must resolve the same application home.
  The status probe reads the shared per-user routing selection. It never
  starts a daemon. The provider cannot connect, arm sharing or upload text.

## Recover a session and add typed context

Open **History** from Live, the clock in the left rail, or `Ctrl+9`.
The list comes from the current transcript folder each time you enter the
page or click **Refresh**. Filter by date, ID or state. Each selection opens
a reusable tab. For a session, **Text**, **Timeline** and **NDJSON** show
the readable transcript, timestamped events and raw journal when available.
Use **Open** for VS Code, **Reveal** for the file manager, or **Copy path**
beside either file. Copying the preview puts only the selected section on
the clipboard. No History action edits the original session or queues a send.

- **Closed** means a completion marker was found in the journal tail.
  **Unconfirmed** can mean an older writer, a session still open, or a crash.
  **Incomplete** flags missing counterparts and damaged journal tails.
  Check **Timeline** for surviving events. If the journal and plain text
  differ, **Journal text** lets you recover the last words separately.
- Studio groups `<id>.plain.txt` and `<id>.detailed.ndjson` by exact stem.
  Standalone text, Markdown and NDJSON files remain available as legacy entries.
  Only direct files in the configured directory are indexed. Private mode
  keeps using the separate Private library under **Recordings**.
- Each plain or journal preview loads up to 2 MiB. Studio shows the first
  64 KiB on screen and copies the full loaded section. It flags partial
  previews and missing speech. Use **Open** to inspect the full file.

### Compose with an appendix

1. In the current Live document or the listening dictation overlay, choose
   **Add appendix**. Type or paste notes and links. The overlay opens a
   small editor only on request. Choose **Done** and return to the target
   application before finishing dictation with your usual hotkey.
2. **Copy all** and the existing paste-on-close action include the speech
   followed by **Appendix (typed)**. The editor autosaves even when
   paste-on-close is off. Clear the editor to remove the current appendix.
   **New document** starts with no typed text.
3. After a restart, open the **Appendix** entry in **History**. Review
   **Message**, **Timeline** or **Typed only**. **Copy message** recovers
   the composition. Recovery never puts an earlier note into a new dictation.

The editor saves local plain text in `<document-uuid>.appendix.json` in the
transcript folder, including when saving spoken transcripts is disabled.
It records journal filenames and utterance sequence numbers for associated
speech. It does not make another copy of the speech. A document can span
several journals or use just part of one. Missing speech, ambiguous IDs or
a read over the 64 MiB journal budget produce a warning. Wait for **Saved
in History** when the last edit matters. After an interruption only the last
completed atomic save is guaranteed. Removing a document from Live leaves its
saved files in History. Start a new document after changing the save folder.

In the Dot profile, typed text stays outside automatic sharing and replay. To send a combined
message, explicitly paste the reviewed text into the existing one-off Dot
draft and use **Share this message** and **Send to Dot**. The normal limits
and destination verification still apply.

### History and composer CLI

```powershell
teamy-transcriber history list
teamy-transcriber history select <id>
teamy-transcriber history select <id> --text
teamy-transcriber history reveal <id> --detailed --path-only
teamy-transcriber window page history
teamy-transcriber history select <id> --hwnd <handle>
```

Use an ID returned by `history list`. Only `--text` prints content.
Omit `--path-only` to open the file manager. Get an existing window handle
from `window list` to select a tab in that window. Standalone reads work
with Studio closed.

```powershell
$current = teamy-transcriber --output-format json composer status | ConvertFrom-Json
'Reference link' | teamy-transcriber composer append --document $current.document --revision $current.revision
$current = teamy-transcriber --output-format json composer status | ConvertFrom-Json
'Replacement note' | teamy-transcriber composer edit --document $current.document --revision $current.revision
teamy-transcriber composer status
```

Composer commands use the live Studio owner and accept an optional `--hwnd`.
They never open Studio or start recording. Pipe UTF-8 on stdin, up to 64 KiB
total. Empty or whitespace-only replacement clears the appendix. Stale IDs or
revisions are rejected. Responses report a byte count and save progress
(`empty`, `saving`, `saved`, `partial`, `failed`) without echoing text.
`partial` means some speech lacked a saved journal reference. Check
`history_id` with `history select` after the write finishes.

## Studio preferences

Open **Settings → Theme** to select **System**, **Light** or **Dark**.
System follows the OS as it changes and falls back to dark if the OS
provides no theme. It is the default for new and existing settings.
The selection applies to Studio, including the dictation overlay, and
persists across launches. It does not change the OS theme or recording state.

Read the saved preference with `teamy-transcriber studio-preferences`.
With Studio closed, use `teamy-transcriber studio-preferences --theme light`
or `--theme dark` to pin the appearance. Use `--theme system` to follow
the OS again. While Studio is open, change the theme in Settings.

**Minimize to tray** is on by default on Windows, including when upgrading.
Click the tray icon or its Show command to restore Studio. Turn the option
off to keep minimized Studio on the taskbar. Minimizing or restoring leaves
recording and sharing alone. Closing can keep Studio resident for connected
sessions. Exit waits for work to drain and warns about unsaved recordings.

Right-click the Windows tray icon and choose **Open transcripts directory**
to open the current transcript folder in Explorer without restoring Studio.
Private mode uses its separate transcripts directory. The legacy Vulkan UI
reads the saved Studio choice on each click. A missing custom folder is
reported instead of opening a different location.

Both profiles accept `teamy-transcriber studio-preferences --minimize-to-tray off`.
In the Dot profile, append `--send-phonemes on` to include IPA in shared speech.
Each switch takes `on`, `off` or `default`. No permission to share is saved.

## Connect to Dot on Windows

Build Transcriber with `.\update.ps1 -BuildProfile Dot`.
Install Teamy Codex with its `dot-jobs` feature beside Teamy Transcriber.
Run `teamy-codex dot-jobs config set` once to select a local connection.
Use `config show` for redacted settings or `config check` to check readiness.
Studio needs no environment variables. Click **Connect to Dot** to start or
reuse the relay. **Disconnect** drops consent and the local connection.
The relay stays available until `teamy-codex dot-jobs stop`. Use
`teamy-codex dot-jobs config clear` to remove the routing selection.

**Paired** confirms a local Vox connection. **Dot ready** means the
private signed subscription is active and its destination has been verified. **Connect to Dot** and `teamy-transcriber dot-bridge connect`
never submit text, start recording or grant permission to send. Use
`teamy-transcriber gui --no-capture` to block capture for one launch.
Normal startup honors your recording settings.

### Verify your private Dot chat

1. Click **Connect to Dot**. If you see **Waiting for Dot listener**, leave
   Studio connected and ask Dot to resume the existing private voice listener.
2. For a new or changed destination, click **Send test wake**. **Wake accepted**
   means the service accepted a generated test. It does not verify the recipient.
3. In the intended private Dot chat, copy just the lowercase code after
   **Marker** in the newest check. Paste or type it into **Receipt marker**
   and click **Verify receipt**. Use the code from the chat, never the wake ID.
   The code expires after five minutes. A new test replaces the previous marker.
   If verification fails or the marker is missing, send another test.
4. **Receipt verified** enables the sharing control and leaves it unchecked.
   On reconnect, **Saved destination verified** means the active callback
   still matches the saved recipient. A changed callback needs a fresh check.

Studio uses the same paired approval call as `teamy-codex dot-jobs approve-push`.
Receipt approval works entirely in Studio. If the tunnel lease expires,
disconnect and reconnect. In ID-only mode, compare the test ID with the
private chat receipt. That mode cannot enable voice sharing.

### Finish a thought and send once from Studio

1. Wait for **Dot ready** and leave **Send messages to Dot** unchecked.
2. Type or paste the text you want into the main window. Alternatively,
   click **Use latest words** to preview the last finalized entry from
   Live. It must be new microphone speech since this preview became
   available. This action replaces the draft and never scans history.
3. Review the preview, check **Share this message**, then click **Send to Dot**.
   Editing or replacing the draft clears the check. One click submits one
   message of up to 2,048 UTF-8 bytes. No popup, timer or automatic retry
   is involved. Check the chat if a send is unconfirmed.

The one-off Dot draft is in memory only. Sending, clearing, disconnecting, switching to
automatic sharing or entering Private mode drops it. For a headless one-off
message, close Studio and pipe bounded UTF-8 text to
`teamy-transcriber dot-bridge send --share-this-message`. That command checks
Private mode and the running verified relay and returns only delivery status.
It cannot access Live, arm sharing or start capture. CTMP has no send operation.

### Include phonemes with words

**Dictation settings → Send phonemes with words** is off by default. Change
it with automatic sharing off. For IPA, choose **Words + Phonemes** and
use **Use latest words** or the automatic mode below. Each finalized
microphone window supplies both the words and its own pronunciation.
The shared text contains the words followed by a new line starting with
`IPA: `. Studio never pairs separate arrivals. Editing a preview removes
the automatic annotation. Typed or pasted text gets no automatic IPA.
Missing IPA or a pair over 2,048 UTF-8 bytes falls back to words alone.
A fitting pair stays together in one event. No IPA is sent on its own.

### Dictation and sharing

1. Click **Connect to Dot** and approve the tunnel in Teamy Broker if prompted.
   Complete verification if prompted and wait for **Dot ready**.
2. Choose **Dictation settings**. **Paste on close** starts enabled and works
   independently of Dot. Choose **Send on popup close** (default) or **Send
   continuously**. You can also change these options in the popup.
3. Check **Send messages to Dot** separately. Wait for arming to finish before
   speaking. Only new, complete microphone windows are eligible. Playback,
   audio and earlier words are excluded. Phonemes require the setting above.
4. Use your dictation hotkey once to open the popup and again to finish.
   Finishing sends remaining words after transcription completes. The ×
   button cancels unsent popup text. A message in flight may still arrive.

For speech outside the popup, choose continuous delivery before enabling sharing in Studio. Enabling from the popup or in on-close mode limits the session to popup dictation, and changing timing cannot expand an active session. Switching back to popup-only discards unsent words; turn sharing off and back on in Studio to start a new session.

By default, continuous delivery waits for a five-second pause or a twenty-second maximum window, with at least three seconds between sends. Adjust all three under **Dictation settings**. Long text splits into batches of up to 2,048 UTF-8 bytes. A healthy session can pass message ten without renewing consent. The local queue holds at most 32 unsent batches and releases capacity as they drain. A retry uses the same ID, sequence and text. A new sharing session starts at sequence 1.

Each batch goes inline to the verified private Dot listener, where Dot can quote the words and reply in the private chat under hosted retention rules. Turning sharing off discards unsent words and cannot recall accepted messages. Private mode, disconnect, a lost connection, and closing Studio end sharing. Preferences are saved separately.

See **Private voice push** in Teamy Codex's `docs/dot-jobs.md` for setup and CLI alternatives.