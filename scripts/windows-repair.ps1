#requires -Version 7.4
#requires -RunAsAdministrator
[CmdletBinding()]
param([switch]$RenewCertificate)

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
$service = Assert-ServiceBinding $state
Assert-AgentBinding $state
$tls = Join-Path $release 'scripts\tls.ps1'
Assert-TrustedFile $tls $signer
$identity = @{ Hostname=$state.Hostname; ServiceSid=$serviceSid; ConfigRoot=$configRoot }
if (-not $RenewCertificate) { & $tls -Action Verify @identity }
if ($service.State -eq 'Running') {
    if ($service.ProcessId -le 4) { throw 'SCM reported an invalid running process.' }
    $process = [Diagnostics.Process]::GetProcessById($service.ProcessId)
    try {
        $retained = $process.SafeHandle
        $created = $process.StartTime.ToUniversalTime()
        $path = $process.MainModule.FileName
        if ($path -ne "$release\murmurio-service.exe") { throw 'Unexpected service image.' }
        Assert-TrustedFile $path $signer
        $instance = Get-CimInstance Win32_Process -Filter "ProcessId=$($service.ProcessId)"
        $binding = Assert-ServiceBinding $state
        if ($binding.State -ne 'Running' -or $binding.ProcessId -ne $service.ProcessId -or
            $process.HasExited -or $instance.ExecutablePath -ne $path -or
            [Math]::Abs(($instance.CreationDate.ToUniversalTime() - $created).TotalMilliseconds) -ge 1) {
            throw 'The service process changed while its identity was being verified.'
        }
        # A forced exit must not let SCM restart the process during certificate replacement.
        if ($RenewCertificate) { Invoke-ServiceControl config $serviceName start= disabled }
        $request = Start-Process -FilePath $sc -ArgumentList 'stop',$serviceName -WindowStyle Hidden -PassThru
        if (-not $request.WaitForExit(30000)) { $request.Kill() }
        $request.Dispose()
        if (-not $process.WaitForExit(10000)) {
            $current = Assert-ServiceBinding $state
            if ($current.State -notin 'Running','Stop Pending' -or
                ($current.State -eq 'Running' -and $current.ProcessId -ne $process.Id)) {
                throw 'Inconsistent service state. No process was terminated.'
            }
            Add-Type -Name VerifiedProcess -Namespace MurmurIO -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)]
public static extern bool TerminateProcess(Microsoft.Win32.SafeHandles.SafeProcessHandle handle, uint status);
'@
            if (-not [MurmurIO.VerifiedProcess]::TerminateProcess($retained, 1) -or -not $process.WaitForExit(3000)) {
                throw 'Could not confirm exit of the verified service. Capture must remain fenced.'
            }
            if (-not $RenewCertificate) { Start-Sleep -Seconds 6 }
        }
    } finally {
        $process.Dispose()
    }
} elseif ($service.State -ne 'Stopped') {
    throw 'Cannot establish a safe process identity from a pending service state.'
}
$current = Assert-ServiceBinding $state
if ($RenewCertificate) {
    if ($current.StartMode -ne 'Disabled') { Invoke-ServiceControl config $serviceName start= disabled }
    $current = Assert-ServiceBinding $state
    if ($current.State -ne 'Stopped' -or $current.StartMode -ne 'Disabled') {
        throw 'Certificate renewal requires a confirmed service stop.'
    }
    try {
        & $tls -Action Renew @identity
    } catch {
        # Restart after rollback only if the prior managed leaf still verifies.
        $failure = $_
        & $tls -Action Verify @identity
        Invoke-ServiceControl config $serviceName start= auto
        Start-Service -Name $serviceName
        throw $failure
    }
    & $tls -Action Verify @identity
    Invoke-ServiceControl config $serviceName start= auto
}
if ($current.State -eq 'Stopped') { Start-Service -Name $serviceName }
(Get-Service -Name $serviceName).WaitForStatus('Running', [TimeSpan]::FromSeconds(30))
Write-Output 'MurmurIO is running. Review capture status in the owner tray.'
