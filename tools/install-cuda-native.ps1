[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Root,
    [string]$CudaRoot = $env:CUDA_PATH,
    [switch]$Stop
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$installRoot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Root)
$destination = Join-Path $installRoot 'bin'
if ([string]::IsNullOrWhiteSpace($CudaRoot)) { throw 'Set CUDA_PATH or pass -CudaRoot.' }
$cuda = (Resolve-Path -LiteralPath $CudaRoot).Path

# Build and resolve all dependencies before changing the installation. This
# script never changes PATH, downloads weights, or registers a background app.
& (Join-Path $PSScriptRoot 'build-cuda-native.ps1') -CudaRoot $cuda
Push-Location $repo
try {
    $metadataJson = & cargo metadata --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Could not resolve the Cargo target directory.' }
    $metadata = $metadataJson | ConvertFrom-Json
    $release = Join-Path $metadata.target_directory 'release'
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
    $executable = Join-Path $destination 'teamy-transcriber.exe'
    if ($Stop) {
        $running = @(Get-Process -Name 'teamy-transcriber' -ErrorAction SilentlyContinue | Where-Object {
            -not $_.Path -or [string]::Equals($_.Path, $executable, [StringComparison]::OrdinalIgnoreCase)
        })
        foreach ($process in $running) {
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
        & cargo install --path $repo --root $installRoot --locked --bin teamy-transcriber --force
        if ($LASTEXITCODE -ne 0) { throw 'Native installation failed.' }
    } finally {
        $env:CUDA_PATH = $savedCuda
    }
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        throw "Missing installed executable: $executable"
    }
    & 'D:/Repos/Azure/Cloud-Terrastodon/tools/package-ctmp.ps1' -Executable $executable -Dependencies @($dependencies.Name)
    # Match the TTS installer's loader check: runtime DLLs must be usable
    # beside the executable, without compiler directories on PATH.
    $savedPath = $env:PATH
    try {
        $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
        # Pipe output so PowerShell waits on the GUI-subsystem executable.
        $versionOutput = (& $executable --version | Out-String).Trim()
        if ($LASTEXITCODE -ne 0) { throw 'Installed executable failed its runtime DLL check.' }
        if (-not [string]::IsNullOrWhiteSpace($versionOutput)) {
            Write-Output $versionOutput
        }
    } finally {
        $env:PATH = $savedPath
    }
    # Ask Windows Explorer to refresh cached icons for the updated executable.
    $ie4uinit = Join-Path $env:SystemRoot 'System32\ie4uinit.exe'
    if (Test-Path -LiteralPath $ie4uinit -PathType Leaf) {
        & $ie4uinit -show
    }
    Write-Output "Installed native CUDA transcription: $executable"
    $resolved = Get-Command teamy-transcriber -CommandType Application -ErrorAction SilentlyContinue
    if ($resolved -and [string]::Equals($resolved.Source, $executable, [StringComparison]::OrdinalIgnoreCase)) {
        Write-Output 'teamy-transcriber on PATH now resolves to this installation.'
    } else {
        Write-Output "To select it in a terminal, put $destination before other installations on PATH."
    }
} finally {
    Pop-Location
}
