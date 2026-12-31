<#
.SYNOPSIS
Build and install the CUDA version of Teamy Transcriber.
.DESCRIPTION
Installs into CARGO_INSTALL_ROOT, then CARGO_HOME, then the user's .cargo
directory unless -Root is supplied. Stages CUDA runtime DLLs beside the
executable and verifies it can start without CUDA directories on PATH.
Requires Rust, the Windows C++ build tools and a CUDA toolkit. Model weights
and existing application settings are preserved; no weights are downloaded.
The default Auto profile preserves an existing packaged build's Dot capability.
New installs are Standalone. Use -BuildProfile Dot to include the opt-in bridge or
-BuildProfile Standalone to explicitly omit it. Neither choice arms sharing.
Add -TinyAsr to include optional CPU word recognition. Auto preserves this
capability on updates. Use -TinyAsr:$false to explicitly omit it.
With -Stop, an open Studio window is reopened after successful installation.
Pass -Sign to Authenticode-sign the installed executable via teamy-broker
(Tier 2 app-code-signing) before launching Studio, and/or -SignScripts to sign
the update/install PowerShell scripts. Both flags are opt-in.
.EXAMPLE
./update.ps1
.EXAMPLE
./update.ps1 -BuildProfile Standalone
.EXAMPLE
./update.ps1 -BuildProfile Dot
.EXAMPLE
./update.ps1 -Stop
.EXAMPLE
./update.ps1 -Stop -Sign
.EXAMPLE
./update.ps1 -Root C:\path\to\isolated-install -CudaRoot C:\path\to\cuda
#>
[CmdletBinding()]
param(
    [string]$Root,
    [string]$CudaRoot = $env:CUDA_PATH,
    [switch]$Stop,
    [switch]$Sign,
    [switch]$SignScripts,
    [switch]$TinyAsr,
    [ValidateSet('Auto', 'Standalone', 'Dot')][string]$BuildProfile = 'Auto'
)

$ErrorActionPreference = 'Stop'

$brokerCmd = $null
if ($Sign -or $SignScripts) {
    $brokerCmd = Get-Command teamy-broker -ErrorAction SilentlyContinue
    if (-not $brokerCmd) {
        Write-Error "teamy-broker was not found on PATH. Install teamy-broker or omit -Sign / -SignScripts for standalone unsigned builds."
        exit 1
    }
}
if ([string]::IsNullOrWhiteSpace($Root)) {
    # Match Cargo's usual install location. An explicit root remains useful
    # for side-by-side installations and isolated verification.
    $Root = if (-not [string]::IsNullOrWhiteSpace($env:CARGO_INSTALL_ROOT)) {
        $env:CARGO_INSTALL_ROOT
    } elseif (-not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
        $env:CARGO_HOME
    } else {
        Join-Path ([Environment]::GetFolderPath('UserProfile')) '.cargo'
    }
}
$savedPath = $env:PATH
try {
    # The cc crate supplies MSVC to the CUDA build, but its nvcc -E probe
    # also needs to find cl.exe on PATH before that configuration is applied.
    if (-not (Get-Command cl.exe -CommandType Application -ErrorAction SilentlyContinue)) {
        $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
        if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) {
            throw 'Visual Studio Installer was not found. Install the Visual Studio C++ build tools.'
        }

        # Drain vswhere so LASTEXITCODE describes this probe even in a fresh
        # shell or after an earlier failed command.
        $compiler = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\cl.exe' |
            Select-Object -First 1 -Wait
        if ($LASTEXITCODE -ne 0 -or -not $compiler) {
            throw 'The x64 MSVC compiler was not found. Install the Visual Studio C++ build tools.'
        }

        $compilerDirectory = Split-Path -Path $compiler -Parent
        $env:PATH = "$compilerDirectory;$savedPath"
    }

    $optionalFeatures = @{}
    if ($PSBoundParameters.ContainsKey('TinyAsr')) { $optionalFeatures.TinyAsr = $TinyAsr }
    # cc already gets the compiler family from MSVC for actual CUDA builds.
    # Suppress only the redundant NVCC family probe warnings, including cached ones.
    & (Join-Path $PSScriptRoot 'tools/install-cuda-native.ps1') -Root $Root -CudaRoot $CudaRoot -BuildProfile $BuildProfile -Stop:$Stop -Sign:$Sign -SignScripts:$SignScripts @optionalFeatures 2>&1 |
        ForEach-Object {
            $message = $_.ToString()
            if ($message -match '^warning: teamy-whisper-native@[^:]+: Compiler family detection failed (?:since it does not define|due to error: (?:ToolFamilyMacroNotFound:|ToolExecError:.*"nvcc" "-E" .*detect_compiler_family\.c))') {
                return
            }

            if ($_ -is [System.Management.Automation.ErrorRecord]) {
                [Console]::Error.WriteLine($message)
            } else {
                $_
            }
        }
} finally {
    $env:PATH = $savedPath
}

if ($SignScripts) {
    & $brokerCmd.Source sign `
        $PSCommandPath `
        --tier app-code-signing `
        --target-app teamy-transcriber-scripts `
        --purpose "Sign teamy-transcriber PowerShell script" `
        --requesting-app teamy-transcriber-install
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
}
