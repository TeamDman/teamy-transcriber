# Windows, PowerShell 7. Generate a fresh local SAPI corpus and measure only
# those files with an explicit CPU engine and isolated settings. No devices.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Executable,
    [Parameter(Mandatory)][string]$ModelDirectory,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [ValidateRange(1,10)][int]$Runs = 3
)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $Executable).ProviderPath
$model = (Resolve-Path -LiteralPath $ModelDirectory).ProviderPath
if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'Specify a Transcriber executable.' }
if (Test-Path -LiteralPath $OutputDirectory) { throw 'Choose a new output directory.' }
$root = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
$inputDir = Join-Path $root 'speech'
$voice = & (Join-Path $PSScriptRoot 'synthetic-speech.ps1') -OutputDirectory $inputDir
$exeSha = (Get-FileHash -LiteralPath $exe).Hash
$glossary = 'Teamy,Rust,PowerShell,GitHub,CUDA,JSON'

function Get-Words([string]$Text) {
    [regex]::Matches($Text.ToLowerInvariant(), "[a-z0-9]+(?:'[a-z0-9]+)?") | ForEach-Object Value
}

function Get-WordDistance([string]$Reference, [string]$Text) {
    $a = @(Get-Words $Reference)
    $b = @(Get-Words $Text)
    $prev = 0..$b.Count
    for ($i = 1; $i -le $a.Count; ++$i) {
        $next = [int[]]::new($b.Count + 1)
        $next[0] = $i
        for ($j = 1; $j -le $b.Count; ++$j) {
            $cost = [int]($a[$i - 1] -cne $b[$j - 1])
            $next[$j] = [Math]::Min([int]$prev[$j - 1] + $cost, 1 + [Math]::Min([int]$prev[$j], $next[$j - 1]))
        }
        $prev = $next
    }
    return $prev[$b.Count]
}

function Measure-Recognition([string[]]$Arguments, [string]$Receipt) {
    $info = [Diagnostics.ProcessStartInfo]::new($exe)
    $info.WorkingDirectory = $root
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.StandardOutputEncoding = [Text.Encoding]::UTF8
    $info.Environment['TEAMY_TRANSCRIBER_HOME_DIR'] = Join-Path $root 'app'
    $info.Environment['TEAMY_TRANSCRIBER_CACHE_DIR'] = Join-Path $root 'cache'
    $info.Environment['TEAMY_TRANSCRIBER_NO_DAEMON'] = '1'
    $info.Environment['CUDA_VISIBLE_DEVICES'] = '-1'
    foreach ($name in 'TEAMY_TRANSCRIBER_MODEL_DIR','TEAMY_TRANSCRIBER_PHONE_MODEL_DIR','TEAMY_TRANSCRIBER_AUTOSTART_DAEMON') {
        [void]$info.Environment.Remove($name)
    }
    foreach ($arg in (@('--output-format','json') + $Arguments)) { $info.ArgumentList.Add($arg) }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $p = [Diagnostics.Process]::Start($info)
    try {
        $out = $p.StandardOutput.ReadToEndAsync()
        $err = $p.StandardError.ReadToEndAsync()
        $p.StandardInput.Close()
        $peak = 0L
        $privateBytes = 0L
        $cpu = 0
        while (!$p.WaitForExit(20)) {
            if ($watch.Elapsed.TotalMinutes -gt 4) { throw "Inspect unresponsive synthetic worker PID $($p.Id)" }
            try {
                $p.Refresh()
                $peak = [Math]::Max($peak, $p.PeakWorkingSet64)
                $privateBytes = [Math]::Max($privateBytes, $p.PrivateMemorySize64)
                $cpu = $p.TotalProcessorTime.TotalMilliseconds
            } catch [InvalidOperationException] { if (!$p.HasExited) { throw } }
        }
        $watch.Stop()
        $json = $out.GetAwaiter().GetResult()
        $errors = $err.GetAwaiter().GetResult()
        if ($p.ExitCode) { throw "Synthetic recognition failed with status $($p.ExitCode). $errors" }
        try { $cpu = $p.TotalProcessorTime.TotalMilliseconds } catch [InvalidOperationException] {}
        $data = $json | ConvertFrom-Json
        [IO.File]::WriteAllText((Join-Path $root "$Receipt.json"), $json)
        return [pscustomobject]@{
            report = $data
            wall_ms = $watch.ElapsedMilliseconds
            cpu_ms = [Math]::Round($cpu)
            peak_ws_mib = [Math]::Round($peak / 1MB, 1)
            sampled_private_mib = [Math]::Round($privateBytes / 1MB, 1)
        }
    } finally { $p.Dispose() }
}

$rows = foreach ($name in 'ordinary','technical','distractors','pause','noise') {
    $wav = Join-Path $inputDir "$name.wav"
    $reference = [IO.File]::ReadAllText((Join-Path $inputDir "$name.txt"))
    $sha = (Get-FileHash -LiteralPath $wav).Hash
    for ($run = 1; $run -le $Runs; ++$run) {
        $compare = @('model','compare','--audio',$wav,'--model-dir',$model)
        $plain = Measure-Recognition $compare "$name-$run-raw"
        $biased = Measure-Recognition ($compare + @('--glossary',$glossary)) "$name-$run-context"
        $batch = Measure-Recognition @('transcribe',$wav,'--no-daemon','--engine','tinyasr','--model-dir',$model) "$name-$run-batch"
        $p = $plain.report
        $b = $biased.report
        $file = $batch.report
        if ($p.glossary_phrases -ne 0 -or $b.glossary_phrases -ne 6 -or $p.final_text -cne $b.final_text -or $p.preview_text -cne $b.preview_text) {
            throw "Glossary affected a non-context decode for $name."
        }
        # The direct, single-input CLI exposes its segments at the top level.
        if (!$file.recording_id -or $null -eq $file.segments -or $null -ne $file.phonemes) {
            throw "Unexpected batch response for $name."
        }
        foreach ($segments in @($p.final_words, $p.streaming_words, $file.segments)) {
            foreach ($word in $segments) {
                if ($word.start_ms -lt 0 -or $word.start_ms -gt $word.end_ms -or $word.end_ms -gt $p.audio_ms + 1) {
                    throw "Out-of-bounds time on $name."
                }
            }
        }
        [pscustomobject]@{
            sample = $name; run = $run; wav_sha256 = $sha; exe_sha256 = $exeSha; voice = $voice
            words = @(Get-Words $reference).Count; audio_ms = $p.audio_ms
            preview_errors = Get-WordDistance $reference $p.preview_text
            stream_errors = Get-WordDistance $reference $p.streaming_text
            glossary_errors = Get-WordDistance $reference $b.streaming_text
            final_errors = Get-WordDistance $reference $p.final_text
            batch_errors = Get-WordDistance $reference $file.text
            preview_to_final_edits = Get-WordDistance $p.preview_text $p.final_text
            stream_to_final_edits = Get-WordDistance $p.streaming_text $p.final_text
            glossary_distractors = if ($name -eq 'distractors') { @(Get-Words $b.streaming_text | Where-Object { $_ -in $glossary.Split(',') }).Count } else { 0 }
            first_preview_audio_ms = $p.first_preview_audio_ms; preview_updates = $p.preview_updates
            partial_corrections = $p.corrected_updates; preview_ms = $p.preview_ms
            stream_ms = $p.streaming_ms; context_ms = $b.streaming_ms; final_ms = $p.file_ms; load_ms = $p.load_ms
            batch_ms = $batch.wall_ms; batch_cpu_ms = $batch.cpu_ms
            batch_peak_ws_mib = $batch.peak_ws_mib; batch_sampled_private_mib = $batch.sampled_private_mib
            no_speech = $file.no_speech; segments = $file.segments.Count
        }
    }
}
if ((Get-FileHash -LiteralPath $exe).Hash -ne $exeSha) { throw 'The executable changed during measurement.' }
$rows | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $root 'results.json') -Encoding utf8
$rows | Format-Table sample,run,words,preview_errors,stream_errors,glossary_errors,final_errors,batch_errors,batch_ms
"Receipts at $root"
