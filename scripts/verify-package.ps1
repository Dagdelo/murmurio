#requires -Version 7.4
[CmdletBinding(DefaultParameterSetName='Release')]
param(
    [Parameter(Mandatory)][string]$PackageRoot,
    [Parameter(Mandatory)][ValidatePattern('\A[0-9a-fA-F]{64}\z')][string]$ExpectedSha256,
    [Parameter(ParameterSetName='Release')][switch]$Installed,
    [Parameter(ParameterSetName='Development')][switch]$Development
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Read-Inventory([string]$Path, [string]$Digest) {
    $file = Get-Item -Force -LiteralPath $Path
    if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $file.Length -gt 16384 -or $file.Length -eq 0) {
        throw 'Invalid inventory file.'
    }
    $bytes = [IO.File]::ReadAllBytes($file.FullName)
    if ([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)) -ne $Digest) {
        throw 'Inventory digest mismatch.'
    }
    $text = [Text.Encoding]::ASCII.GetString($bytes)
    if (-not $text.EndsWith([char]10)) { throw 'Incomplete inventory.' }
    $entries = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
    $last = ''
    foreach ($line in $text.Substring(0, $text.Length - 1).Split([char]10)) {
        if ($line -cnotmatch '\A([0-9a-f]{64})  ([A-Za-z0-9][A-Za-z0-9._-]*(?:/[A-Za-z0-9][A-Za-z0-9._-]*)?)\z') {
            throw 'Malformed inventory entry.'
        }
        $name = $Matches[2]
        if ([StringComparer]::Ordinal.Compare($last, $name) -ge 0) { throw 'Duplicate or unsorted entry.' }
        $entries.Add($name, $Matches[1])
        $last = $name
    }
    $entries
}

$root = Get-Item -Force -LiteralPath $PackageRoot
if (-not $root.PSIsContainer -or $root.FullName -notmatch '^[A-Z]:\\') { throw 'Expected a local directory.' }
for ($item = $root; $null -ne $item; $item = $item.Parent) {
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Linked package root.' }
}

$files = Read-Inventory (Join-Path $root.FullName 'manifest.sha256') $ExpectedSha256
$required = @(
    'murmurio-agent.exe','murmurio-engine.exe','murmurio-service.exe',
    'models/ggml-large-v3-turbo-q5_0.bin','models/ggml-silero-v6.2.0.bin','models/ggml-small-q5_1.bin',
    'native/murmurio-stt.sha256','native/murmurio-stt.exe','native/ggml.dll','native/ggml-base.dll',
    'native/ggml-cpu-x64.dll','native/whisper.dll',
    'scripts/windows-install.ps1','scripts/windows-repair.ps1','scripts/windows-verify.ps1',
    'scripts/windows-uninstall.ps1','scripts/windows-common.ps1','scripts/tls.ps1','scripts/verify-package.ps1',
    'LICENSE','licenses/LICENSE.whisper','licenses/LICENSE.whisper.cpp','licenses/LICENSE.silero','NOTICE.txt'
)
$cuda = 'native/ggml-cuda.dll','native/cublas64_13.dll','native/cublasLt64_13.dll'
if ($files.ContainsKey('native/ggml-cuda.dll')) { $required += $cuda }
foreach ($name in $required) {
    if (-not $files.ContainsKey($name)) { throw "Missing inventory entry $name." }
}
foreach ($name in $files.Keys) {
    if ($name -cnotin $required -and $name -cnotmatch '\Anative/ggml-(?:vulkan|cpu-(?:alderlake|cannonlake|cascadelake|haswell|icelake|sandybridge|skylakex|sse42))\.dll\z') {
        throw "Unexpected inventory entry $name."
    }
}

# Inspect each directory before descending. The package has only one level of subdirectories.
$remaining = [Collections.Generic.HashSet[string]]::new($files.Keys, [StringComparer]::Ordinal)
[void]$remaining.Add('manifest.sha256')
if ($Installed) { [void]$remaining.Add('install.json') }
foreach ($dir in '','native','models','licenses','scripts') {
    $folder = Join-Path $root.FullName $dir
    foreach ($item in Get-ChildItem -Force -LiteralPath $folder) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Linked package entry.' }
        if ($item.PSIsContainer) {
            if ($dir -or $item.Name -cnotin 'native','models','licenses','scripts') { throw 'Unexpected directory.' }
            continue
        }
        $name = if ($dir) { "$dir/$($item.Name)" } else { $item.Name }
        if (-not $remaining.Remove($name) -or $item.Length -eq 0) { throw "Unexpected or empty file $name." }
        if ($files.ContainsKey($name) -and (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash -ne $files[$name]) {
            throw "Package file digest mismatch for $name."
        }
    }
}
if ($remaining.Count) { throw 'Package files missing.' }

$native = Read-Inventory (Join-Path $root.FullName 'native/murmurio-stt.sha256') $files['native/murmurio-stt.sha256']
$runtime = @($files.Keys | Where-Object { $_.StartsWith('native/') -and $_ -cne 'native/murmurio-stt.sha256' })
if ($native.Count -ne $runtime.Count) { throw 'Runtime inventory count mismatch.' }
foreach ($name in $runtime) {
    if ($native[$name.Substring(7)] -cne $files[$name]) { throw "Runtime inventory mismatch for $name." }
}

if (-not $Development) {
    $signer = $null
    foreach ($name in $files.Keys) {
        if ($name -cnotmatch '\A(?:scripts/.+\.ps1|murmurio-[a-z]+\.exe)\z') { continue }
        $sig = Get-AuthenticodeSignature -LiteralPath (Join-Path $root.FullName $name)
        if ($sig.Status -ne 'Valid' -or -not $sig.SignerCertificate) { throw "Invalid release signature on $name." }
        if (-not $signer) { $signer = $sig.SignerCertificate.Thumbprint }
        if ($sig.SignerCertificate.Thumbprint -ne $signer) { throw 'Mixed release publishers.' }
    }
}
