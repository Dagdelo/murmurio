#requires -Version 7.4
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageRoot,
    [string]$BuildRoot = 'D:\murmurio-build',
    [string]$NativeRoot = (Join-Path $BuildRoot 'native/build/dist'),
    [string]$ModelRoot = (Join-Path $BuildRoot 'models'),
    [switch]$Development
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
$release = Join-Path $BuildRoot 'repo/target/release'
$reference = Join-Path $repo 'reference/whisper'

function Assert-Unlinked([string]$Path) {
    $item = Get-Item -Force -LiteralPath $Path
    while ($null -ne $item) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked input $Path." }
        $item = if ($item -is [IO.DirectoryInfo]) { $item.Parent } else { $item.Directory }
    }
}

function Read-Pins([string]$Path) {
    Assert-Unlinked $Path
    if ((Get-Item -LiteralPath $Path).Length -gt 16384) { throw 'Oversized input inventory.' }
    $pins = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($line in Get-Content -LiteralPath $Path) {
        if ($line -cnotmatch '\A([0-9a-f]{64})  ([A-Za-z0-9][A-Za-z0-9._-]+)\z') { throw 'Malformed input inventory.' }
        $pins.Add($Matches[2], $Matches[1])
    }
    $pins
}

$target = [IO.Path]::GetFullPath($PackageRoot, $PWD.ProviderPath).TrimEnd('\')
if ($target -notmatch '^[A-Z]:\\' -or (Test-Path -LiteralPath $target)) {
    throw 'Specify a new local package directory. Existing releases are never overwritten.'
}
$parent = Split-Path $target
$ancestor = $parent
while (-not (Test-Path -LiteralPath $ancestor)) { $ancestor = Split-Path $ancestor }
Assert-Unlinked $ancestor
$native = Read-Pins (Join-Path $NativeRoot 'murmurio-stt.sha256')
$models = Read-Pins (Join-Path $reference 'models.sha256')
$cuda = Read-Pins (Join-Path $reference 'runtime.sha256')
if ($models.Count -ne 3 -or $cuda.Count -ne 2) { throw 'Unexpected pinned inventory.' }
foreach ($item in Get-ChildItem -Force -LiteralPath $NativeRoot) {
    if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        ($item.Name -cne 'murmurio-stt.sha256' -and $item.Name -cnotin $native.Keys)) {
        throw 'Unexpected native input.'
    }
}
if ($native.ContainsKey('ggml-cuda.dll')) {
    foreach ($name in $cuda.Keys) {
        if ($native[$name] -cne $cuda[$name]) { throw "Unpinned CUDA runtime $name." }
    }
}

$payload = [Collections.Generic.SortedDictionary[string,string]]::new([StringComparer]::Ordinal)
foreach ($name in 'murmurio-agent.exe','murmurio-engine.exe','murmurio-service.exe') {
    $payload.Add($name, (Join-Path $release $name))
}
foreach ($name in 'windows-common.ps1','windows-install.ps1','windows-repair.ps1','windows-uninstall.ps1',
    'windows-verify.ps1','tls.ps1','verify-package.ps1') {
    $payload.Add("scripts/$name", (Join-Path $PSScriptRoot $name))
}
foreach ($name in $models.Keys) { $payload.Add("models/$name", (Join-Path $ModelRoot $name)) }
foreach ($name in $native.Keys) { $payload.Add("native/$name", (Join-Path $NativeRoot $name)) }
$payload.Add('native/murmurio-stt.sha256', (Join-Path $NativeRoot 'murmurio-stt.sha256'))
$payload.Add('LICENSE', (Join-Path $repo 'LICENSE'))
foreach ($name in 'LICENSE.whisper','LICENSE.whisper.cpp','LICENSE.silero') {
    $payload.Add("licenses/$name", (Join-Path $reference $name))
}
foreach ($path in $payload.Values) {
    Assert-Unlinked $path
    $file = Get-Item -LiteralPath $path
    if ($file.PSIsContainer -or $file.Length -eq 0) { throw "Invalid input $path." }
}

[void][IO.Directory]::CreateDirectory($parent)
$stage = Join-Path $parent ('.murmurio-stage-' + [Guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Path $stage)
try {
    foreach ($dir in 'native','scripts','licenses','models') {
        [void][IO.Directory]::CreateDirectory((Join-Path $stage $dir))
    }
    $notice = @(
        'MurmurIO local Windows kit'
        'MurmurIO adapts the Tet-a-tet v1.5.4 recognition sidecar and speech host under AGPL-3.0-or-later.'
        'The licenses directory contains the MIT notices for whisper.cpp, ggml, Whisper weights and Silero.'
        'NVIDIA components, when included, remain subject to the local NVIDIA license.'
        'This kit is for local validation. Do not redistribute it.'
    )
    $noticePath = Join-Path $stage 'NOTICE.txt'
    [IO.File]::WriteAllText($noticePath, ($notice -join [char]10) + [char]10)
    $payload.Add('NOTICE.txt', $noticePath)
    $inventory = [Text.StringBuilder]::new()
    foreach ($name in $payload.Keys) {
        $dest = Join-Path $stage $name
        if ($name -ne 'NOTICE.txt') { [IO.File]::Copy($payload[$name], $dest, $false) }
        $digest = (Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($name.StartsWith('models/') -and $models[$name.Substring(7)] -cne $digest) {
            throw "Model pin mismatch for $name."
        }
        if ($name.StartsWith('native/') -and $name -cne 'native/murmurio-stt.sha256' -and
            $native[$name.Substring(7)] -cne $digest) { throw "Runtime pin mismatch for $name." }
        [void]$inventory.Append("$digest  $name").Append([char]10)
    }
    $manifest = Join-Path $stage 'manifest.sha256'
    [IO.File]::WriteAllText($manifest, $inventory.ToString())
    $digest = (Get-FileHash -LiteralPath $manifest -Algorithm SHA256).Hash.ToLowerInvariant()
    & (Join-Path $PSScriptRoot 'verify-package.ps1') -PackageRoot $stage -ExpectedSha256 $digest -Development:$Development
    [IO.Directory]::Move($stage, $target)
    [pscustomobject]@{ PackageRoot=$target; ManifestSha256=$digest; Development=[bool]$Development }
} finally {
    if (Test-Path -LiteralPath $stage) {
        Assert-Unlinked $stage
        if ([IO.Path]::GetDirectoryName($stage) -cne $parent -or
            [IO.Path]::GetFileName($stage) -cnotmatch '^\.murmurio-stage-[0-9a-f]{32}$') { throw 'Invalid staging path.' }
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}
