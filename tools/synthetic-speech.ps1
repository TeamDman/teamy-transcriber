# Reproducible English fixtures only. Never reads recordings or selects a speaker.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputDirectory)

$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath $OutputDirectory) { throw 'Choose a new fixture directory.' }
Add-Type -AssemblyName System.Speech
$root = [IO.Directory]::CreateDirectory($OutputDirectory).FullName
$wave = [System.Speech.AudioFormat.SpeechAudioFormatInfo]::new(
    16000, [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,
    [System.Speech.AudioFormat.AudioChannel]::Mono)
$speaker = [System.Speech.Synthesis.SpeechSynthesizer]::new()
try {
    $speaker.SetOutputToNull()
    $voice = $speaker.GetInstalledVoices() | Where-Object {
        $_.Enabled -and $_.VoiceInfo.Culture.Name -eq 'en-US'
    } | Select-Object -First 1
    if (!$voice) { throw 'Install a local en-US speech synthesis voice.' }
    $speaker.SelectVoice($voice.VoiceInfo.Name)
    $utterances = [ordered]@{
        ordinary = 'The sun came out after the rain. We walked to the station and caught the train home.'
        technical = 'Teamy uses Rust and PowerShell to build a GitHub project. Open the CUDA profiler and check the JSON file.'
        distractors = 'Timmy uses a rusty shovel to dig a hole. Jason found a shell beside the power switch.'
        pause = 'Before the meeting we saved a local copy. After the meeting we reviewed the final report.'
    }
    foreach ($name in $utterances.Keys) {
        $speaker.SetOutputToWaveFile((Join-Path $root "$name.wav"), $wave)
        if ($name -eq 'pause') {
            $prompt = [System.Speech.Synthesis.PromptBuilder]::new()
            $sentences = $utterances[$name].Split('.')
            $prompt.AppendText($sentences[0] + '.')
            $prompt.AppendBreak([TimeSpan]::FromSeconds(2.4))
            $prompt.AppendText($sentences[1].Trim() + '.')
            $speaker.Speak($prompt)
        } else {
            $speaker.Speak($utterances[$name])
        }
        $speaker.SetOutputToNull()
        [IO.File]::WriteAllText((Join-Path $root "$name.txt"), $utterances[$name])
    }
    "Synthetic voice: $($speaker.Voice.Name)"
} finally {
    $speaker.Dispose()
}

# Low-amplitude seeded noise, three seconds at 16 kHz. No human audio.
$file = [IO.File]::Open((Join-Path $root 'noise.wav'), [IO.FileMode]::CreateNew)
$writer = [IO.BinaryWriter]::new($file)
try {
    $writer.Write([Text.Encoding]::ASCII.GetBytes('RIFF'))
    $writer.Write([int]96036)
    $writer.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt '))
    $writer.Write([int]16)
    $writer.Write([int16]1)
    $writer.Write([int16]1)
    $writer.Write([int]16000)
    $writer.Write([int]32000)
    $writer.Write([int16]2)
    $writer.Write([int16]16)
    $writer.Write([Text.Encoding]::ASCII.GetBytes('data'))
    $writer.Write([int]96000)
    $rng = [Random]::new(412)
    for ($i = 0; $i -lt 48000; $i++) { $writer.Write([int16]$rng.Next(-23, 24)) }
} finally {
    $writer.Dispose()
}
[IO.File]::WriteAllText((Join-Path $root 'noise.txt'), '')
