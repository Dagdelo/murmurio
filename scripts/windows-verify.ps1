#requires -Version 7.4
#requires -RunAsAdministrator
[CmdletBinding()]
param([switch]$Provisioning)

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

$state = Assert-InstalledRelease -Provisioning:$Provisioning
if ($state.Signer -ne $signer) { throw 'Unexpected publisher for this installation.' }
$release = Join-Path $applicationRoot $state.Digest
Assert-TrustedFile "$release\scripts\verify-package.ps1" $signer
& "$release\scripts\verify-package.ps1" -PackageRoot $release -ExpectedSha256 $state.Digest -Installed
Assert-TrustedFile "$release\scripts\tls.ps1" $signer
& "$release\scripts\tls.ps1" -Action Verify -Hostname $state.Hostname -ServiceSid $serviceSid -ConfigRoot $configRoot
$service = Assert-ServiceBinding $state
Assert-AgentBinding $state
$failureFlag = Get-ItemPropertyValue -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Services\MurmurIO' -Name FailureActionsOnNonCrashFailures
if ($failureFlag -ne 1) { throw 'Service recovery after a reported failure is disabled.' }
$security = (& $sc sdshow $serviceName | Out-String)
$mode = if ($Provisioning) { 'Disabled' } else { 'Auto' }
if ($LASTEXITCODE -or $service.StartMode -ne $mode -or -not $security.Contains("(A;;LC;;;$($state.OwnerSid))")) {
    throw 'Incorrect service startup or owner status access.'
}
[xml]$task = Export-ScheduledTask -TaskName $taskName -TaskPath '\'
$settings = $task.Task.Settings
if ($settings.MultipleInstancesPolicy -ne 'IgnoreNew' -or $settings.ExecutionTimeLimit -ne 'PT0S' -or
    $settings.DisallowStartIfOnBatteries -ne 'false' -or $settings.StopIfGoingOnBatteries -ne 'false' -or
    $settings.RunOnlyIfIdle -ne 'false' -or $task.Task.Triggers.TimeTrigger.Repetition.Interval -ne 'PT1M' -or
    $task.Task.Triggers.LogonTrigger.UserId -ne $state.OwnerSid -or
    $task.Task.Principals.Principal.LogonType -ne 'InteractiveToken') {
    throw 'Task scheduling, battery policy or owner binding failed verification.'
}
$scheduler = New-Object -ComObject Schedule.Service
$scheduler.Connect()
$taskSecurity = $scheduler.GetFolder('\').GetTask($taskName).GetSecurityDescriptor(4)
if (-not $taskSecurity.Contains($serviceSid)) { throw 'The service SID has no access to the guard task.' }
[pscustomobject]@{
    Release = $release
    OwnerSid = $state.OwnerSid
    Hostname = $state.Hostname
    RecordRoot = Get-RecordRoot $state.RecordDrive
    ServiceState = $service.State
    Task = $taskName
}
