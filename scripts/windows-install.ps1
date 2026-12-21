#requires -Version 7.4
#requires -RunAsAdministrator
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('\AS-1-(?:5-21|12-1)-(?:\d+-){3}\d+\z')][string]$OwnerSid,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ManifestSha256,
    [ValidateSet('C','D')][string]$RecordDrive = 'D',
    [switch]$ApproveCertificate
)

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

$owner = [Security.Principal.SecurityIdentifier]::new($OwnerSid).Translate([Security.Principal.NTAccount])
$source = Split-Path $PSScriptRoot
Assert-LocalPath $source
$verify = Join-Path $PSScriptRoot 'verify-package.ps1'
Assert-TrustedFile $verify $signer
& $verify -PackageRoot $source -ExpectedSha256 $ManifestSha256
$controlVolume = Get-VolumeIdentity C
$RecordDrive = $RecordDrive.ToUpperInvariant()
$recordVolume = Get-VolumeIdentity $RecordDrive
$dataRoot = Get-RecordRoot $RecordDrive
$parents = @((Split-Path $applicationRoot), (Split-Path $configRoot))
if ($RecordDrive -eq 'D') { $parents += 'D:\' }
foreach ($parent in $parents) {
    Assert-LocalPath $parent
    $acl = Get-Acl -LiteralPath $parent
    foreach ($ace in $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {
        if ($ace.AccessControlType -eq 'Allow' -and $ace.IdentityReference.Value -notin @('S-1-5-18','S-1-5-32-544','S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464') -and
            -not ($ace.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
            ($ace.FileSystemRights -band [Security.AccessControl.FileSystemRights]'DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership')) {
            throw "Untrusted principals can replace children in $parent."
        }
    }
}
$inventory = Get-ChildItem -LiteralPath $source -Recurse -Force -File
if ((Get-Volume -DriveLetter C).SizeRemaining -lt (1000000000 + ($inventory | Measure-Object Length -Sum).Sum) -or
    (Get-Volume -DriveLetter $RecordDrive).SizeRemaining -lt 1000000000) { throw 'Insufficient writer or installation headroom.' }
foreach ($file in 'vcruntime140.dll','vcruntime140_1.dll','msvcp140.dll') {
    if (-not (Test-Path -LiteralPath (Join-Path ([Environment]::SystemDirectory) $file))) {
        throw "Missing VC runtime library $file."
    }
}

# Keep a single retry record before changing any files or service bindings.
$ManifestSha256 = $ManifestSha256.ToLowerInvariant()
$key = Get-Item -LiteralPath $registry -ErrorAction SilentlyContinue
$pending = if ($key -and $key.GetValue('Pending')) { $key.GetValue('Pending') | ConvertFrom-Json }
$metadata = @{ OwnerSid=$OwnerSid; Signer=$signer; ControlVolume=$controlVolume;
              RecordVolume=$recordVolume; RecordDrive=$RecordDrive }
$previous = ''
if ($pending) {
    foreach ($name in $metadata.Keys) {
        if ($pending.$name -ne $metadata[$name]) { throw "Interrupted installation has a different $name." }
    }
    if ($ManifestSha256 -notin $pending.Target,$pending.Previous -or
        $pending.Hostname -notmatch '^murmurio-[0-9a-f]{32}\.localhost$') {
        throw 'Resume with the original signed package or the previous verified release.'
    }
    $previous = $pending.Previous
    $hostname = $pending.Hostname
} elseif ($key -and $key.ValueCount) {
    $state = Assert-InstalledRelease
    foreach ($name in $metadata.Keys) {
        if ($state.$name -ne $metadata[$name]) { throw "The upgrade cannot change $name." }
    }
    if ($state.Schema -ne 1 -or $state.Digest -eq $ManifestSha256) {
        throw 'The installer only supports a different release with the same v1 schema.'
    }
    $null = Assert-ServiceBinding $state
    Assert-AgentBinding $state
    $previous = $state.Digest
    $hostname = $state.Hostname
} else {
    if (Get-Service $serviceName -ErrorAction SilentlyContinue) { throw 'Service name already in use.' }
    if (Get-ScheduledTask -TaskName $taskName -TaskPath '\' -ErrorAction SilentlyContinue) { throw 'Task name already in use.' }
    foreach ($path in $applicationRoot,$configRoot,$dataRoot) {
        if (Test-Path -LiteralPath $path) { throw "Refusing to adopt existing path $path." }
    }
    $hostname = 'murmurio-' + [Guid]::NewGuid().ToString('N') + '.localhost'
}
if (-not $previous -and -not $ApproveCertificate) { throw 'Fresh setup requires explicit approval for local TLS leaf trust.' }
if ($previous) {
    if ($previous -notmatch '^[0-9a-f]{64}$') { throw 'Invalid previous release identity.' }
    & $verify -PackageRoot "$applicationRoot\$previous" -ExpectedSha256 $previous -Installed
    Assert-ProtectedDirectory $configRoot -Private
    Assert-ProtectedDirectory $dataRoot -Private
}
$identity = @{ Hostname=$hostname; ServiceSid=$serviceSid; ConfigRoot=$configRoot }
if ($previous -and -not $ApproveCertificate) {
    Assert-TrustedFile "$PSScriptRoot\tls.ps1" $signer
    & "$PSScriptRoot\tls.ps1" -Action Verify @identity
}
$metadata.Hostname = $hostname
if (-not $pending) {
    $pending = $metadata + @{ Target=$ManifestSha256; Previous=$previous }
    if (-not $key) { New-Item -Path $registry -ErrorAction Stop | Out-Null }
    New-ItemProperty -LiteralPath $registry -Name Pending -PropertyType String -Value ($pending | ConvertTo-Json -Compress) | Out-Null
}
if (-not (Test-Path -LiteralPath $applicationRoot)) { New-InstallationDirectory $applicationRoot }
Assert-ProtectedDirectory $applicationRoot
$release = Join-Path $applicationRoot $ManifestSha256
if (-not (Test-Path -LiteralPath $release)) {
    $stage = Join-Path $applicationRoot ".partial-$ManifestSha256"
    if (-not (Test-Path -LiteralPath $stage)) { New-InstallationDirectory $stage }
    Assert-ProtectedDirectory $stage
    foreach ($file in $inventory) {
        Assert-LocalPath $file.FullName
        $destination = Join-Path $stage ([IO.Path]::GetRelativePath($source, $file.FullName))
        $folder = Split-Path $destination
        [IO.Directory]::CreateDirectory($folder) | Out-Null
        Assert-LocalPath $folder
        if (Test-Path -LiteralPath $destination) { Assert-LocalPath $destination }
        [IO.File]::Copy($file.FullName, $destination, $true)
    }
    if (Test-Path -LiteralPath "$stage\install.json") { Assert-LocalPath "$stage\install.json" }
    @{ owner_sid=$OwnerSid; service_sid=$serviceSid; hostname=$hostname } |
        ConvertTo-Json -Compress | Set-Content -LiteralPath "$stage\install.json" -Encoding utf8NoBOM
    & $verify -PackageRoot $stage -ExpectedSha256 $ManifestSha256 -Installed
    [IO.Directory]::Move($stage,$release)
}
Assert-ProtectedDirectory $release
& $verify -PackageRoot $release -ExpectedSha256 $ManifestSha256 -Installed
$saved = Get-Content -Raw -LiteralPath "$release\install.json" | ConvertFrom-Json
if ($saved.owner_sid -ne $OwnerSid -or $saved.service_sid -ne $serviceSid -or $saved.hostname -ne $hostname) {
    throw 'Incompatible release metadata.'
}

# Each registration may still point at the previous release if power failed between updates.
$svc = Get-CimInstance -ClassName Win32_Service -Filter "Name='MurmurIO'"
$task = Get-ScheduledTask -TaskName $taskName -TaskPath '\' -ErrorAction SilentlyContinue
if ($svc) {
    $current = if ($svc.PathName -eq ('"' + "$applicationRoot\$previous\murmurio-service.exe" + '"')) { $previous } else { $pending.Target }
    $null = Assert-ServiceBinding @{ Digest=$current } -Provisioning
    Assert-TrustedFile "$applicationRoot\$current\murmurio-service.exe" $signer
}
if ($task) {
    $current = if ($task.Actions[0].Execute -eq "$applicationRoot\$previous\murmurio-agent.exe") { $previous } else { $pending.Target }
    Assert-AgentBinding @{ Digest=$current; OwnerSid=$OwnerSid }
    Assert-TrustedFile "$applicationRoot\$current\murmurio-agent.exe" $signer
}
$tls = Join-Path $release 'scripts\tls.ps1'
Assert-TrustedFile $tls $signer
if ($svc -or $task) { Stop-VerifiedProcesses ([bool]$task) ([bool]$svc) }
# v1 updates switch the binary only. Keep a single live database and deletion ledger.
if (-not $previous) {
    foreach ($path in $configRoot,$dataRoot) {
        if (-not (Test-Path -LiteralPath $path)) { New-InstallationDirectory $path -Private }
        Assert-ProtectedDirectory $path -Private
    }
    & $tls -Action Install @identity
} elseif ($ApproveCertificate) {
    & $tls -Action Renew @identity
}
$serviceImage = '"' + "$release\murmurio-service.exe" + '"'
if ($svc) { Invoke-ServiceControl config $serviceName binPath= $serviceImage }
else { Invoke-ServiceControl create $serviceName type= own start= disabled obj= 'NT AUTHORITY\LocalService' binPath= $serviceImage }
Invoke-ServiceControl sidtype $serviceName unrestricted
Invoke-ServiceControl failure $serviceName reset= 86400 actions= 'restart/5000/restart/15000/restart/60000'
Invoke-ServiceControl failureflag $serviceName 1
$security = (& $sc sdshow $serviceName | Out-String).Trim()
if ($LASTEXITCODE -or -not $security.StartsWith('D:')) { throw 'Could not read the service security descriptor.' }
$ownerQuery = "(A;;LC;;;$OwnerSid)"
if (-not $security.Contains($ownerQuery)) {
    $end = $security.IndexOf('S:')
    if ($end -lt 0) { $end = $security.Length }
    Invoke-ServiceControl sdset $serviceName $security.Insert($end,$ownerQuery)
}
$metadata.Digest = $ManifestSha256
foreach ($item in $metadata.GetEnumerator()) {
    New-ItemProperty -LiteralPath $registry -Name $item.Key -Value $item.Value -PropertyType String -Force | Out-Null
}
New-ItemProperty -LiteralPath $registry -Name Schema -Value 1 -PropertyType DWord -Force | Out-Null
$agent = [Security.SecurityElement]::Escape("$release\murmurio-agent.exe")
$start = (Get-Date).AddMinutes(1).ToString('yyyy-MM-ddTHH:mm:ss')
$xml = @"
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger><UserId>$OwnerSid</UserId></LogonTrigger>
    <TimeTrigger><Repetition><Interval>PT1M</Interval></Repetition><StartBoundary>$start</StartBoundary></TimeTrigger>
  </Triggers>
  <Principals><Principal id="Owner"><UserId>$OwnerSid</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <Enabled>false</Enabled>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Owner"><Exec><Command>$agent</Command></Exec></Actions>
</Task>
"@
$scheduler = New-Object -ComObject Schedule.Service
$scheduler.Connect()
$folder = $scheduler.GetFolder('\')
$taskAcl = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGX;;;$serviceSid)"
# TASK_DONT_ADD_PRINCIPAL_ACE, create or update, TASK_LOGON_INTERACTIVE_TOKEN
$flags = if ($task) { 0x14 } else { 0x12 }
$folder.RegisterTask($taskName, $xml, $flags, $OwnerSid, $null, 3, $taskAcl) | Out-Null
try {
    & "$release\scripts\windows-verify.ps1" -Provisioning
    Invoke-ServiceControl config $serviceName start= demand
    Start-Service -Name $serviceName
    (Get-Service -Name $serviceName).WaitForStatus('Running', [TimeSpan]::FromSeconds(30))
    Invoke-ServiceControl config $serviceName start= auto
    Enable-ScheduledTask -TaskName $taskName -TaskPath '\' | Out-Null
} catch {
    Stop-VerifiedProcesses $true $true
    throw
}
Remove-ItemProperty -LiteralPath $registry -Name Pending
Write-Output "MurmurIO is installed for $owner. Use the tray to open the dashboard."
