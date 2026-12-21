#requires -Version 7.4
using namespace System.Management.Automation.Language

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Inspect the signed entry points without loading them or accessing SCM, the registry or a certificate store.
function Read-EntryPoint([string]$Name) {
    $errors = $null
    $file = Join-Path $PSScriptRoot "windows-$Name.ps1"
    $tree = [Parser]::ParseFile($file, [ref]$null, [ref]$errors)
    if ($errors.Count) { throw $errors[0] }
    $tree.EndBlock.Statements
}
$install = Read-EntryPoint install
$verify = Read-EntryPoint verify
$repair = Read-EntryPoint repair
if ('Invoke-ServiceControl failureflag $serviceName 1' -notin $install.Extent.Text) {
    throw 'Handled service errors would not trigger recovery.'
}

function Get-ItemPropertyValue($LiteralPath,$Name) {
    if ($LiteralPath -ne 'HKLM:\SYSTEM\CurrentControlSet\Services\MurmurIO' -or $Name -ne 'FailureActionsOnNonCrashFailures') {
        throw 'Incorrect recovery registry binding.'
    }
    $mockFlag
}
$checks = @($verify | Where-Object { $_.Extent.Text -match '^(?:\$failureFlag = Get-ItemPropertyValue |if \(\$failureFlag )' })
if ($checks.Count -ne 2) { throw 'Missing service recovery verification.' }
$check = [scriptblock]::Create($checks.Extent.Text -join [Environment]::NewLine)
foreach ($mockFlag in 0,1) {
    $accepted = $true
    try { & $check } catch { $accepted = $false }
    if ($accepted -ne [bool]$mockFlag) { throw "Unexpected recovery decision for flag $mockFlag." }
}

$rotation = @($install | Where-Object { $_.Extent.Text -match '-Action Renew' })
if ($rotation.Count -ne 1 -or $rotation[0].Extent.Text -notmatch 'elseif \(\$ApproveCertificate\)' -or
    $rotation[0].Extent.StartOffset -lt ($install | Where-Object { $_.Extent.Text -match 'Stop-VerifiedProcesses \(\[bool\]' }).Extent.EndOffset) {
    throw 'Upgrade renewal requires approval after drain.'
}

$renew = @($repair | Where-Object { $_.Extent.Text.StartsWith('if ($RenewCertificate)') })
if ($renew.Count -ne 1) { throw 'Missing explicit repair renewal.' }
$renewal = [scriptblock]::Create($renew[0].Extent.Text)
$serviceName = 'MurmurIO'
$current = @{State='Stopped'; StartMode='Disabled'}
$state = @{}
$identity = @{}
$actions = [Collections.Generic.List[string]]::new()
function Assert-ServiceBinding($State) { $current }
function Invoke-ServiceControl { $actions.Add(($args -join ' ')) }
function Start-Service($Name) { $actions.Add("start $Name") }
$tls = {
    param($Action)
    $actions.Add($Action)
    if ($failRenew -and $Action -eq 'Renew') { throw 'Synthetic failure' }
    if ($failVerify -and $Action -eq 'Verify') { throw 'Invalid prior leaf' }
}
$failVerify = $false
foreach ($RenewCertificate in $false,$true) {
    $failRenew = $false
    & $renewal
    $expected = if ($RenewCertificate) { 'Renew,Verify,config MurmurIO start= auto' } else { '' }
    if (($actions -join ',') -ne $expected) { throw 'Incorrect renewal order or approval.' }
    $actions.Clear()
}
$RenewCertificate = $failRenew = $true
try { & $renewal } catch { if ($_.Exception.Message -ne 'Synthetic failure') { throw } }
if (($actions -join ',') -ne 'Renew,Verify,config MurmurIO start= auto,start MurmurIO') {
    throw 'Repair must verify the restored leaf before restarting.'
}
$actions.Clear()
$failVerify = $true
try { & $renewal } catch { if ($_.Exception.Message -ne 'Invalid prior leaf') { throw } }
if (($actions -join ',') -ne 'Renew,Verify') { throw 'The service must stay disabled after a failed rollback.' }
$actions.Clear()
$current.State = 'Running'
$blocked = $false
try { & $renewal } catch { $blocked = $true }
if (-not $blocked -or $actions.Count) { throw 'Renewal accepted a running service.' }
Write-Output 'Service recovery and signed renewal policy tests passed.'
