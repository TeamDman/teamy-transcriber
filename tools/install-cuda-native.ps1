[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Root,
    [string]$CudaRoot = $env:CUDA_PATH,
    [switch]$Stop,
    [switch]$Sign,
    [switch]$SignScripts,
    [switch]$TinyAsr,
    [ValidateSet('Auto', 'Standalone', 'Dot')][string]$BuildProfile = 'Auto'
)

$ErrorActionPreference = 'Stop'

# Build the packager in Transcriber's locked graph. Its Cargo artifact identifies
# both the executable and the exact Git source containing the staging script.
function Resolve-CtmpPackager {
    $artifacts = @(
        & cargo build --locked --package cloud_terrastodon_ctmp --bin ctmp-package --message-format=json-render-diagnostics |
            ForEach-Object { $_ | ConvertFrom-Json } |
            Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'ctmp-package' -and $_.executable }
    )
    if ($LASTEXITCODE -ne 0 -or $artifacts.Count -ne 1 -or $artifacts[0].package_id -notlike 'git+*') {
        throw 'Could not resolve ctmp-package from the pinned Cloud Terrastodon dependency.'
    }
    $artifact = $artifacts[0]
    $crate = Split-Path -Parent $artifact.manifest_path
    $script = Get-Item -LiteralPath (Join-Path $crate '../../tools/package-ctmp.ps1')
    $packager = Get-Item -LiteralPath $artifact.executable
    [pscustomobject]@{ Script = $script.FullName; Executable = $packager.FullName }
}

# Inspect the packaged CTMP command tree without loading or executing an old
# binary. PE resource entries are relative to the resource directory. Follow
# RT_RCDATA / CTMP / neutral language, as in cloud_terrastodon_ctmp::Manifest.
function Get-TranscriberPackageProfile([string]$Executable, [ref]$HasTinyAsr) {
    $stream = [IO.File]::OpenRead($Executable)
    try {
        $pe = [System.Reflection.PortableExecutable.PEReader]::new($stream)
        try {
            $table = $pe.PEHeaders.PEHeader.ResourceTableDirectory
            $reader = $pe.GetSectionData($table.RelativeVirtualAddress).GetReader(0, $table.Size)
            foreach ($id in @(10, 0x4354, 0)) {
                $reader.Offset += 12
                $named = $reader.ReadUInt16()
                $count = $reader.ReadUInt16()
                $reader.Offset += 8 * $named
                $entry = $null
                for ($i = 0; $i -lt $count; $i++) {
                    $key = $reader.ReadUInt32()
                    $value = $reader.ReadUInt32()
                    if ($key -eq $id) {
                        if ($null -ne $entry) { throw 'Ambiguous CTMP resource.' }
                        $entry = $value
                    }
                }
                if (($id -eq 0 -and ($named -ne 0 -or $count -ne 1)) -or
                    $null -eq $entry -or [bool]($entry -band 0x80000000u) -ne ($id -ne 0)) {
                    throw 'Missing or invalid CTMP resource.'
                }
                $reader.Offset = $entry -band 0x7fffffff
            }
            $address = $reader.ReadUInt32()
            $size = $reader.ReadUInt32()
            if ($size -gt 8MB) { throw 'Oversized CTMP resource.' }
            $reader.Offset = $address - $table.RelativeVirtualAddress
            $json = $reader.ReadUTF8($size)
        } finally {
            $pe.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
    $manifest = $json | ConvertFrom-Json -AsHashtable -Depth 100
    $command = $manifest.mods[0].commands[0]
    if ($manifest.protocol -ne 3 -or $manifest.provider -cne 'teamy-transcriber' -or
        $manifest.mods.Count -ne 1 -or $manifest.mods[0].commands.Count -ne 1 -or
        $command.name -cne 'teamy-transcriber' -or $command.children.name -cnotcontains 'gui') {
        throw 'Unrecognized Transcriber manifest.'
    }
    if ($null -ne $HasTinyAsr) {
        $models = $command.children | Where-Object { $_.name -ceq 'model' }
        $HasTinyAsr.Value = $models.children.name -ccontains 'compare'
    }
    if ($command.children.name -ccontains 'dot-bridge') { return 'Dot' }
    return 'Standalone'
}

$brokerCmd = $null
if ($Sign -or $SignScripts) {
    $brokerCmd = Get-Command teamy-broker -ErrorAction SilentlyContinue
    if (-not $brokerCmd) {
        throw 'teamy-broker was not found on PATH. Install teamy-broker or omit -Sign / -SignScripts for standalone unsigned builds.'
    }
}
$repo = Split-Path $PSScriptRoot -Parent
$installRoot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Root)
$destination = Join-Path $installRoot 'bin'
$executable = Join-Path $destination 'teamy-transcriber.exe'
if ($BuildProfile -eq 'Auto') {
    if (Test-Path -LiteralPath $executable -PathType Leaf) {
        try {
            $installedTiny = $false
            $BuildProfile = Get-TranscriberPackageProfile $executable ([ref]$installedTiny)
            if (!$PSBoundParameters.ContainsKey('TinyAsr')) { $TinyAsr = $installedTiny }
        } catch {
            throw "Could not identify the installed profile. Choose -BuildProfile Standalone or -BuildProfile Dot explicitly. $_"
        }
    } else {
        $BuildProfile = 'Standalone'
    }
}
Write-Output "Transcriber build profile: $BuildProfile"
$features = if ($BuildProfile -eq 'Dot') { @('--features', 'dot') } else { @() }
if ($TinyAsr) { $features = @($features | Where-Object { $_ }) + @('--features', 'tinyasr-cpu') }
Write-Output "TinyASR CPU support: $([bool]$TinyAsr)"
if ([string]::IsNullOrWhiteSpace($CudaRoot)) { throw 'Set CUDA_PATH or pass -CudaRoot.' }
$cuda = (Resolve-Path -LiteralPath $CudaRoot).Path

# Build and resolve all dependencies before changing the installation. This
# script never changes PATH, downloads weights, or registers a background app.
& (Join-Path $PSScriptRoot 'build-cuda-native.ps1') -CudaRoot $cuda -BuildProfile $BuildProfile -TinyAsr:$TinyAsr
Push-Location $repo
try {
    $metadataJson = & cargo metadata --locked --no-deps --format-version 1 @features
    if ($LASTEXITCODE -ne 0) { throw 'Could not resolve the Cargo target directory.' }
    $metadata = $metadataJson | ConvertFrom-Json
    $release = Join-Path $metadata.target_directory 'release'
    $ctmp = Resolve-CtmpPackager
    $dependencies = @()
    foreach ($pattern in @('cudart64_*.dll', 'cublas64_*.dll', 'cublasLt64_*.dll')) {
        $files = @(Get-ChildItem -LiteralPath $release -Filter $pattern -File)
        if ($files.Count -ne 1) { throw "Expected one staged dependency matching $pattern; clean up obsolete staged versions first." }
        $dependencies += $files
    }
    # Cargo's bin directory may be shared with other applications. Reuse only
    # identical libraries, rather than replacing a DLL used by another program.
    foreach ($file in $dependencies) {
        $target = Join-Path $destination $file.Name
        if ((Test-Path -LiteralPath $target) -and
            (Get-FileHash -LiteralPath $target).Hash -ne (Get-FileHash -LiteralPath $file.FullName).Hash) {
            throw "A different $($file.Name) already exists in $destination. Choose a separate -Root."
        }
    }
    New-Item -ItemType Directory -Path $destination -Force | Out-Null
    foreach ($file in $dependencies) {
        $target = Join-Path $destination $file.Name
        if (-not (Test-Path -LiteralPath $target)) { Copy-Item -LiteralPath $file.FullName -Destination $target }
    }
    $reopenStudio = $false
    if ($Stop) {
        # The semantic CLI identifies the Studio root even when Get-Process reports a console or tray handle.
        $studioWindows = @()
        if (Test-Path -LiteralPath $executable -PathType Leaf) {
            try {
                $windowJson = & $executable window list --output-format json
                if ($LASTEXITCODE -ne 0) { throw "window list exit code $LASTEXITCODE" }
                $studioWindows = @($windowJson | ConvertFrom-Json)
            } catch {
                Write-Warning "Could not enumerate existing Studio windows: $_"
            }
        }
        $running = @(Get-Process -Name 'teamy-transcriber' -ErrorAction SilentlyContinue | Where-Object {
            -not $_.Path -or [string]::Equals($_.Path, $executable, [StringComparison]::OrdinalIgnoreCase)
        })
        foreach ($process in $running) {
            # Reopen only the installed Studio window, not an interrupted CLI job.
            if ([string]::Equals($process.Path, $executable, [StringComparison]::OrdinalIgnoreCase) -and
                ((@($studioWindows | Where-Object { $_.pid -eq $process.Id })).Count -gt 0 -or
                    ($process.MainWindowHandle -ne 0 -and $process.MainWindowTitle -eq 'Teamy Transcriber'))) {
                $reopenStudio = $true
            }
            Write-Output "Stopping running teamy-transcriber (PID $($process.Id))..."
            if (-not $process.CloseMainWindow() -or -not $process.WaitForExit(5000)) {
                Stop-Process -Id $process.Id -Force
                $process.WaitForExit()
            }
        }
        if ($running.Count -gt 0) {
            Start-Sleep -Milliseconds 150
        }
    }
    $savedCuda = $env:CUDA_PATH
    try {
        $env:CUDA_PATH = $cuda
        & cargo install --path $repo --root $installRoot --locked --bin teamy-transcriber --force @features
        if ($LASTEXITCODE -ne 0) { throw 'Native installation failed.' }
    } finally {
        $env:CUDA_PATH = $savedCuda
    }
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        throw "Missing installed executable: $executable"
    }
    & $ctmp.Script -Packager $ctmp.Executable -Executable $executable -Dependencies @($dependencies.Name)
    $packagedTiny = $false
    if ((Get-TranscriberPackageProfile $executable ([ref]$packagedTiny)) -ne $BuildProfile -or
        $packagedTiny -ne [bool]$TinyAsr) {
        throw "Packaged executable did not match the requested $BuildProfile profile."
    }
    if ($Sign) {
        & $brokerCmd.Source sign `
            $executable `
            --tier app-code-signing `
            --target-app teamy-transcriber `
            --purpose "Sign teamy-transcriber binary" `
            --requesting-app teamy-transcriber-install
        if ($LASTEXITCODE -ne 0) {
            throw "teamy-broker sign exited with code $LASTEXITCODE"
        }
    }
    # Match the TTS installer's loader check: runtime DLLs must be usable
    # beside the executable, without compiler directories on PATH.
    $savedPath = $env:PATH
    try {
        $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
        # Capture the version for the installer receipt.
        $versionOutput = (& $executable --version | Out-String).Trim()
        if ($LASTEXITCODE -ne 0) { throw 'Installed executable failed its runtime DLL check.' }
        if (-not [string]::IsNullOrWhiteSpace($versionOutput)) {
            Write-Output $versionOutput
        }
    } finally {
        $env:PATH = $savedPath
    }
    # Side-by-side staging should not refresh Explorer for the active install.
    $resolved = Get-Command teamy-transcriber -CommandType Application -ErrorAction SilentlyContinue
    $onPath = $resolved -and [string]::Equals($resolved.Source, $executable, [StringComparison]::OrdinalIgnoreCase)
    $ie4uinit = Join-Path $env:SystemRoot 'System32\ie4uinit.exe'
    if ($onPath -and (Test-Path -LiteralPath $ie4uinit -PathType Leaf)) {
        & $ie4uinit -show
    }
    if ($reopenStudio) {
        Write-Output 'Reopening Teamy Transcriber Studio...'
        $studio = Start-Process -FilePath $executable -ArgumentList 'gui' -WindowStyle Normal -PassThru
        # Wait only for the native window, not model loading or capture readiness.
        # This is a diagnostic deadline, not a lifetime limit for the launched app.
        $deadline = [DateTimeOffset]::UtcNow.AddSeconds(30)
        $window = $null
        do {
            if ($studio.HasExited) { break }
            $windowJson = & $executable window list --output-format json
            if ($LASTEXITCODE -ne 0) { break }
            $window = @($windowJson | ConvertFrom-Json | Where-Object { $_.pid -eq $studio.Id }) | Select-Object -First 1
            if (-not $window) { Start-Sleep -Milliseconds 250 }
        } until ($window -or [DateTimeOffset]::UtcNow -ge $deadline)
        if ($window -and (-not $window.visible -or $window.minimized -or $window.on_screen -eq $false)) {
            # Request recovery once, only for the newly launched Studio.
            & $executable window show --hwnd $window.hwnd --output-format json
            Start-Sleep -Milliseconds 250
            $windowJson = & $executable window list --output-format json
            if ($LASTEXITCODE -eq 0) {
                $window = @($windowJson | ConvertFrom-Json | Where-Object { $_.pid -eq $studio.Id }) | Select-Object -First 1
            } else {
                $window = $null
            }
        }
        if ($window -and $window.visible -and -not $window.minimized -and $window.on_screen -eq $true) {
            Write-Output "Reopened Studio on screen (PID $($studio.Id), HWND $($window.hwnd))."
        } else {
            Write-Warning "Installed successfully, but Studio's usable on-screen placement could not be confirmed (PID $($studio.Id))."
        }
    }
    Write-Output "Installed native CUDA transcription: $executable"
    if ($onPath) {
        Write-Output 'teamy-transcriber on PATH now resolves to this installation.'
    } else {
        Write-Output "To select it in a terminal, put $destination before other installations on PATH."
    }
} finally {
    Pop-Location
}

if ($SignScripts) {
    & $brokerCmd.Source sign `
        $PSCommandPath `
        --tier app-code-signing `
        --target-app teamy-transcriber-scripts `
        --purpose "Sign teamy-transcriber PowerShell script" `
        --requesting-app teamy-transcriber-install
    if ($LASTEXITCODE -ne 0) {
        throw "teamy-broker sign exited with code $LASTEXITCODE"
    }
}
