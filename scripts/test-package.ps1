#requires -Version 7.4
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Assert-Rejected([string]$Reason, [scriptblock]$Action) {
    try { & $Action }
    catch {
        if ($_.Exception.Message -notmatch $Reason) { throw }
        return
    }
    throw "Expected rejection matching $Reason."
}

function New-SyntheticFiles([string]$Root, [string[]]$Names) {
    foreach ($name in $Names) {
        $path = Join-Path $Root $name
        [IO.File]::WriteAllText($path, "Synthetic $name")
        (Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant() + "  $name"
    }
}

$work = [IO.Directory]::CreateTempSubdirectory('murmurio-package-').FullName
try {
    $scripts = Join-Path $work 'scripts'
    $pins = Join-Path $work 'reference/whisper'
    $native = Join-Path $work 'native/build/dist'
    $release = Join-Path $work 'repo/target/release'
    $models = Join-Path $work 'offline-models'
    foreach ($dir in $scripts,$pins,$native,$release,$models) { [void][IO.Directory]::CreateDirectory($dir) }
    foreach ($name in 'package.ps1','verify-package.ps1') {
        [IO.File]::Copy((Join-Path $PSScriptRoot $name), (Join-Path $scripts $name))
    }
    $package = Join-Path $scripts 'package.ps1'
    $verify = Join-Path $scripts 'verify-package.ps1'
    $null = New-SyntheticFiles $work @('LICENSE')
    $null = New-SyntheticFiles $scripts @('windows-common.ps1','windows-install.ps1','windows-repair.ps1',
        'windows-uninstall.ps1','windows-verify.ps1','tls.ps1')
    $null = New-SyntheticFiles $pins @('LICENSE.whisper','LICENSE.whisper.cpp','LICENSE.silero')
    $null = New-SyntheticFiles $release @('murmurio-service.exe','murmurio-agent.exe','murmurio-engine.exe')
    $weights = New-SyntheticFiles $models @('ggml-large-v3-turbo-q5_0.bin','ggml-silero-v6.2.0.bin','ggml-small-q5_1.bin')
    [IO.File]::WriteAllLines("$pins\models.sha256", $weights)
    $runtime = New-SyntheticFiles $native @('cublas64_13.dll','cublasLt64_13.dll','ggml-base.dll',
        'ggml-cpu-x64.dll','ggml-cuda.dll','ggml-vulkan.dll','ggml.dll','murmurio-stt.exe','whisper.dll')
    [IO.File]::WriteAllText("$native\murmurio-stt.sha256", ($runtime -join [char]10) + [char]10)
    [IO.File]::WriteAllLines("$pins\runtime.sha256", $runtime[0..1])

    $options = @{ BuildRoot=$work; ModelRoot=$models; Development=$true }
    $root = Join-Path $work 'kit'
    $one = & $package -PackageRoot $root @options
    $two = & $package -PackageRoot "$work\kit-two" @options
    $digest = $one.ManifestSha256
    if ($digest -cne $two.ManifestSha256) { throw 'Packaging is not deterministic.' }
    $argsForCheck = @{ PackageRoot=$root; ExpectedSha256=$digest }
    & $verify @argsForCheck -Development
    Assert-Rejected 'Existing releases' { & $package -PackageRoot $root @options }
    Assert-Rejected 'Invalid release signature' { & $verify @argsForCheck }
    Assert-Rejected 'Inventory digest mismatch' { & $verify -PackageRoot $root -ExpectedSha256 ('0' * 64) -Development }

    $extra = Join-Path $root 'install.json'
    [IO.File]::WriteAllText($extra, '{}')
    Assert-Rejected 'Unexpected or empty' { & $verify @argsForCheck -Development }
    Assert-Rejected 'Invalid release signature' { & $verify @argsForCheck -Installed }
    [IO.File]::Delete($extra)
    $link = Join-Path $root 'link'
    [void](New-Item -ItemType Junction -Path $link -Target $models)
    try { Assert-Rejected 'Linked package entry' { & $verify @argsForCheck -Development } }
    finally { [IO.Directory]::Delete($link) }

    $manifest = Join-Path $root 'manifest.sha256'
    $original = [IO.File]::ReadAllText($manifest)
    foreach ($bad in 'LICENSE/../bad','../outside','C:\outside','LICENSE:stream','LICENSE\bad') {
        [IO.File]::WriteAllText($manifest, $original.Replace('  LICENSE' + [char]10, "  $bad" + [char]10))
        $changed = (Get-FileHash -LiteralPath $manifest).Hash
        Assert-Rejected 'Malformed inventory' { & $verify -PackageRoot $root -ExpectedSha256 $changed -Development }
    }
    [IO.File]::WriteAllText($manifest, $original + $original)
    $changed = (Get-FileHash -LiteralPath $manifest).Hash
    Assert-Rejected 'Duplicate or unsorted' { & $verify -PackageRoot $root -ExpectedSha256 $changed -Development }
    [IO.File]::WriteAllText($manifest, $original)
    $agent = Join-Path $root 'murmurio-agent.exe'
    [IO.File]::AppendAllText($agent, 'tampered')
    Assert-Rejected 'Package file digest mismatch' { & $verify @argsForCheck -Development }
    [IO.File]::Delete($agent)
    Assert-Rejected 'Package files missing' { & $verify @argsForCheck -Development }

    [IO.File]::AppendAllText("$models\ggml-small-q5_1.bin", 'changed')
    Assert-Rejected 'Model pin mismatch' { & $package -PackageRoot "$work\bad" @options }
    [IO.File]::WriteAllText("$native\extra.dll", 'extra')
    Assert-Rejected 'Unexpected native input' { & $package -PackageRoot "$work\bad" @options }
    if (Test-Path -LiteralPath "$work\bad") { throw 'Failed package became visible.' }
    Write-Output 'Synthetic package checks passed.'
} finally {
    $temp = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetTempPath())
    if ([IO.Path]::GetDirectoryName($work) -ne $temp -or
        [IO.Path]::GetFileName($work) -notlike 'murmurio-package-*' -or
        ((Get-Item -Force -LiteralPath $work).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Invalid temporary test directory.'
    }
    Remove-Item -LiteralPath $work -Recurse -Force
}
