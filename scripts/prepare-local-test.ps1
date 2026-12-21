#requires -Version 7.4
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageRoot,
    [Parameter(Mandatory)][ValidatePattern('\A[0-9a-fA-F]{64}\z')][string]$ExpectedSha256
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Assert-Unlinked([string]$Path) {
    if ($Path -notmatch '^[A-Z]:\\') { throw "Expected a local path, got $Path." }
    $item = Get-Item -Force -LiteralPath $Path
    while ($null -ne $item) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked path $Path." }
        $item = if ($item -is [IO.DirectoryInfo]) { $item.Parent } else { $item.Directory }
    }
}

$local = [Environment]::GetFolderPath('LocalApplicationData')
$desktop = [Environment]::GetFolderPath('DesktopDirectory')
Assert-Unlinked $local
Assert-Unlinked $desktop
$root = Join-Path $local 'MurmurIO Test'
$link = Join-Path $desktop 'MurmurIO Test.lnk'
if ((Test-Path -LiteralPath $root) -or (Test-Path -LiteralPath $link)) {
    throw 'Existing test directories and shortcuts are never overwritten.'
}

$binary = Join-Path (Split-Path $PSScriptRoot) 'target/local/release/murmurio-service.exe'
Assert-Unlinked $binary
foreach ($name in 'verify-package.ps1','test-browser.ps1','tls.ps1') {
    Assert-Unlinked (Join-Path $PSScriptRoot $name)
}
& (Join-Path $PSScriptRoot 'verify-package.ps1') -PackageRoot $PackageRoot -ExpectedSha256 $ExpectedSha256 -Development

$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetSecurityDescriptorSddlForm("O:${sid}D:P(A;OICI;FA;;;$sid)(A;OICI;FA;;;SY)")
$stage = Join-Path $local ('.murmurio-stage-' + [Guid]::NewGuid().ToString('N'))
[IO.FileSystemAclExtensions]::Create([IO.DirectoryInfo]::new($stage), $acl)
try {
    Assert-Unlinked $stage
    foreach ($name in 'native','models','licenses','LICENSE','NOTICE.txt') {
        Copy-Item -LiteralPath (Join-Path $PackageRoot $name) -Destination $stage -Recurse
    }
    [void][IO.Directory]::CreateDirectory((Join-Path $stage 'scripts'))
    foreach ($name in 'test-browser.ps1','tls.ps1') {
        [IO.File]::Copy((Join-Path $PSScriptRoot $name), (Join-Path $stage "scripts/$name"))
    }
    [IO.File]::Copy($binary, (Join-Path $stage 'MurmurIO Test.exe'))

    $exe = Join-Path $root 'MurmurIO Test.exe'
    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut((Join-Path $stage 'MurmurIO Test.lnk'))
    $shortcut.TargetPath = $exe
    $shortcut.Arguments = '--local'
    $shortcut.WorkingDirectory = $root
    $shortcut.Save()

    [IO.Directory]::Move($stage, $root)
    $stage = $null
    [IO.File]::Move((Join-Path $root 'MurmurIO Test.lnk'), $link)
    $saved = $shell.CreateShortcut($link)
    if ($saved.TargetPath -ne $exe -or $saved.Arguments -cne '--local' -or $saved.WorkingDirectory -ne $root) {
        throw 'Local test shortcut verification failed.'
    }
    [pscustomobject]@{ Executable=$exe; Shortcut=$link }
} finally {
    if ($stage) {
        Assert-Unlinked $stage
        [IO.Directory]::Delete($stage, $true)
    }
}
