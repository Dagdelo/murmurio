#requires -Version 7.4
#requires -RunAsAdministrator
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$signature = Get-AuthenticodeSignature -LiteralPath $PSCommandPath
$common = Join-Path $PSScriptRoot 'windows-common.ps1'
$library = Get-AuthenticodeSignature -LiteralPath $common
if ($signature.Status -ne 'Valid' -or $library.Status -ne 'Valid' -or
    $signature.SignerCertificate.Thumbprint -ne $library.SignerCertificate.Thumbprint) {
    throw 'This operation requires signed release scripts from the same publisher.'
}
$signer = $signature.SignerCertificate.Thumbprint
. $common

$state = Assert-InstalledRelease
if ($state.Signer -ne $signer) { throw 'Unexpected publisher for this installation.' }
$release = Join-Path $applicationRoot $state.Digest
Assert-TrustedFile "$release\scripts\tls.ps1" $signer
$dataRoot = Get-RecordRoot $state.RecordDrive
Stop-InstalledRelease $state
& "$release\scripts\tls.ps1" -Action Uninstall -Hostname $state.Hostname -ServiceSid $serviceSid -ConfigRoot $configRoot
Unregister-ScheduledTask -TaskName $taskName -TaskPath '\' -Confirm:$false
Invoke-ServiceControl delete $serviceName
Remove-Item -LiteralPath $registry
Write-Output "Service, task and installation trust removed. Records and settings remain at $dataRoot and $configRoot. Signed releases remain at $applicationRoot."
