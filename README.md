# teamy-transcriber

Local microphone and Windows playback transcription with Whisper words and PhoneticXeus IPA phonemes.

## Install

On Windows, you'll need PowerShell 7, an NVIDIA GPU, the CUDA Toolkit, Rust with the Visual Studio C++ Build Tools, and the Hugging Face CLI (`hf`).

Run these commands from this repository. The installer places one executable in Cargo's bin directory, which must be on `PATH`. PowerShell waits for CLI commands to finish. Double-click the same executable or run `teamy-transcriber gui` to open Studio; Studio releases a console created just for it at startup, though Windows may briefly show one on double-click.

~~~powershell
./update.ps1 # Build and install teamy-transcriber and stage the CUDA DLLs beside it.
hf download TeamDman/teamy-transcriber-whisper-large-v3 --revision ca74fe211e39bcb869ae19204c39b7b4a2967107
teamy-transcriber model prepare
hf download changelinglab/PhoneticXeus model.safetensors config.json ipa_vocab.json --revision 3a8d860fa68f8936ceb4196651221215bab9dae4 --local-dir ./phone-model
teamy-transcriber model prepare-phones --source-dir ./phone-model
~~~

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
teamy-transcriber.exe dot-bridge connect
teamy-transcriber.exe dot-bridge request-share
teamy-transcriber.exe dot-bridge status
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

Open the native Teamy-Transcriber desktop window.

USAGE:
    teamy-transcriber.exe gui [--no-capture]
~~~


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

The command captures the default Windows microphone and playback device in one process. Both sources share the loaded Whisper and phoneme models. As recognition finishes, each entry prints its UTC capture time and a `Mic` or `Playback` label.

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
  transcription as a stream, model inspection, read-only `dot-bridge status`,
  and `dot-bridge request-share`. The latter queues one short-lived UI prompt
  without storing any words, granting consent, or starting capture. The
  provider and Studio must resolve the same application home.
  The status probe reads the shared per-user routing selection. It never
  starts a daemon. The provider cannot connect, arm sharing or upload text.

## Connect to Dot on Windows

Install Teamy Codex with its `dot-jobs` feature beside Teamy Transcriber.
Run `teamy-codex dot-jobs config set` once to select a local connection.
Use `config show` for redacted settings or `config check` to check readiness.
Studio needs no environment variables. Click **Connect to Dot** to start or
reuse the relay. **Disconnect** drops consent and the local connection.
The relay stays available until `teamy-codex dot-jobs stop`. Use
`teamy-codex dot-jobs config clear` to remove the routing selection.

**Paired locally** confirms a verified local Vox connection. **Dot delivery
ready** means a private signed subscription is active and its destination
has been verified. **Connect to Dot** and `teamy-transcriber dot-bridge connect`
never submit text, start recording or grant permission to send. Use
`teamy-transcriber gui --no-capture` to block capture for one launch.
Normal startup honors your recording settings.

### Dictation and sharing

1. Click **Connect to Dot** and approve the tunnel in Teamy Broker if prompted.
   Wait for **Dot delivery ready**.
2. Choose **Dictation settings**. **Paste on close** starts enabled and works
   independently of Dot. Choose **Send on popup close** (default) or **Send
   continuously**. You can also change these options in the popup.
3. Check **Send messages to Dot** separately. Wait for arming to finish before
   speaking. Only new, complete microphone windows are eligible. Playback,
   phonemes, audio and earlier words are excluded.
4. Use your dictation hotkey once to open the popup and again to finish.
   Finishing sends remaining words after transcription completes. The ×
   button cancels unsent popup text. A message in flight may still arrive.

For speech outside the popup, choose continuous delivery before enabling sharing in Studio. Enabling from the popup or in on-close mode limits the session to popup dictation, and changing timing cannot expand an active session. Switching back to popup-only discards unsent words; turn sharing off and back on in Studio to start a new session.

By default, continuous delivery waits for a five-second pause or a twenty-second maximum window, with at least three seconds between sends. Adjust all three under **Dictation settings**. Long text splits into batches of up to 2,048 UTF-8 bytes. One opt-in keeps delivering messages while healthy; only the local unsent queue is bounded (32 batches), reclaiming capacity as messages are delivered.

Each batch goes inline to the verified private Dot listener, where Dot can quote the words and reply in the private chat under hosted retention rules. Turning sharing off discards unsent words and cannot recall accepted messages. Private mode, disconnect, a lost connection, and closing Studio end sharing. Preferences are saved separately.

**Send test wake** sends generated routing data with no microphone text. In ID-only mode, compare the ID with the receipt in the private chat; in voice mode, verify the separate test marker in the receipt once to authorize sharing. If the tunnel lease expires, disconnect and reconnect. If Studio is waiting for a subscription after a daemon restart, resume the voice listener while the tunnel is online. See **Private voice push** in Teamy Codex's `docs/dot-jobs.md` for setup and recipient verification.