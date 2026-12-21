#requires -Version 7.4
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$serviceName = 'MurmurIO'
$taskName = 'MurmurIO Agent'
$applicationRoot = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'MurmurIO'
$configRoot = 'C:\ProgramData\MurmurIO'
function Get-RecordRoot([ValidateSet('C','D')][string]$Drive) {
    if ($Drive -eq 'C') { return (Join-Path $configRoot 'records') }
    'D:\MurmurIO'
}
$registry = 'HKLM:\SOFTWARE\MurmurIO'
$sc = Join-Path ([Environment]::SystemDirectory) 'sc.exe'
$serviceSid = [regex]::Match((& $sc showsid $serviceName | Out-String), 'S-1-5-80-(\d+-){4}\d+').Value
if (-not $serviceSid) { throw 'SCM did not return a service SID.' }

function Invoke-ServiceControl {
    & $sc @args
    if ($LASTEXITCODE) { throw "SCM operation failed with $LASTEXITCODE." }
}

function Assert-TrustedFile([string]$Path, [string]$Signer) {
    $sig = Get-AuthenticodeSignature -LiteralPath $Path
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Thumbprint -ne $Signer) {
        throw "Invalid release signature on $Path."
    }
}

function Assert-LocalPath([string]$Path) {
    if ($Path -notmatch '^[A-Z]:\\' -or [IO.Path]::GetFullPath($Path) -ne $Path) {
        throw "Expected a normalized local path, got $Path."
    }
    $item = Get-Item -Force -LiteralPath $Path
    while ($null -ne $item) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Reparse point in protected path $Path."
        }
        $item = if ($item -is [IO.DirectoryInfo]) { $item.Parent } else { $item.Directory }
    }
}

function Assert-ProtectedDirectory([string]$Path, [switch]$Private) {
    Assert-LocalPath $Path
    $acl = Get-Acl -LiteralPath $Path
    $admins = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
    if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $admins) {
        throw "Unexpected owner for $Path."
    }
    foreach ($ace in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        $sid = $ace.IdentityReference.Value
        if ($ace.AccessControlType -ne 'Allow' -or $sid -in $admins) { continue }
        if ($Private -and $sid -eq $serviceSid) { continue }
        if ($Private -or ($ace.FileSystemRights -band [Security.AccessControl.FileSystemRights]'Write,Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership')) {
            throw "Unexpected write or private-data access on $Path."
        }
    }
}

function New-InstallationDirectory([string]$Path, [switch]$Private) {
    if (Test-Path -LiteralPath $Path) { throw "Refusing to adopt an existing directory $Path." }
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $access = if ($Private) { "(A;OICI;0x1301bf;;;$serviceSid)" } else { '(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;LS)' }
    $acl.SetSecurityDescriptorSddlForm("O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)$access")
    [IO.FileSystemAclExtensions]::Create([IO.DirectoryInfo]::new($Path), $acl)
    Assert-ProtectedDirectory $Path -Private:$Private
}

function Get-VolumeIdentity([string]$Drive) {
    $volume = Get-Volume -DriveLetter $Drive
    if ($volume.FileSystem -ne 'NTFS' -or $volume.DriveType -ne 'Fixed' -or -not $volume.UniqueId) {
        throw "Expected fixed NTFS volume $Drive."
    }
    $volume.UniqueId
}

function Assert-InstalledRelease([switch]$Provisioning) {
    $state = Get-ItemProperty -LiteralPath $registry
    if ($state.PSObject.Properties['Pending'] -and -not $Provisioning) {
        throw 'Resume the interrupted signed installation before servicing this release.'
    }
    if ($state.RecordDrive -notin 'C','D' -or $state.Digest -notmatch '^[0-9a-f]{64}$' -or $state.Hostname -notmatch '^murmurio-[0-9a-f]{32}\.localhost$' -or
        $state.ControlVolume -ne (Get-VolumeIdentity C) -or $state.RecordVolume -ne (Get-VolumeIdentity $state.RecordDrive)) {
        throw 'Installation identity or volume mismatch.'
    }
    $root = Join-Path $applicationRoot $state.Digest
    Assert-ProtectedDirectory $applicationRoot
    Assert-ProtectedDirectory $root
    Assert-ProtectedDirectory $configRoot -Private
    Assert-ProtectedDirectory (Get-RecordRoot $state.RecordDrive) -Private
    $config = Get-Content -Raw -LiteralPath "$root\install.json" | ConvertFrom-Json
    if ($config.owner_sid -ne $state.OwnerSid -or $config.service_sid -ne $serviceSid -or $config.hostname -ne $state.Hostname) {
        throw 'Installation metadata mismatch.'
    }
    foreach ($binary in 'murmurio-service.exe','murmurio-agent.exe','murmurio-engine.exe') {
        Assert-LocalPath "$root\$binary"
        Assert-TrustedFile "$root\$binary" $state.Signer
    }
    $state
}

function Assert-ServiceBinding($State, [switch]$Provisioning) {
    $svc = Get-CimInstance -ClassName Win32_Service -Filter "Name='MurmurIO'"
    $expected = Join-Path $applicationRoot "$($State.Digest)\murmurio-service.exe"
    $sidType = (Get-Item 'HKLM:\SYSTEM\CurrentControlSet\Services\MurmurIO').GetValue('ServiceSidType',0)
    if (-not $svc -or $svc.ServiceType -ne 'Own Process' -or $svc.StartName -ne 'NT AUTHORITY\LocalService' -or
        $svc.PathName -ne ('"' + $expected + '"') -or
        ($sidType -ne 1 -and -not ($Provisioning -and $svc.StartMode -eq 'Disabled' -and $svc.State -eq 'Stopped'))) {
        throw 'The registered service or its identity differs from this installation.'
    }
    $svc
}

function Assert-AgentBinding($State) {
    $task = Get-ScheduledTask -TaskName $taskName -TaskPath '\'
    $expected = Join-Path $applicationRoot "$($State.Digest)\murmurio-agent.exe"
    $user = $task.Principal.UserId
    if ($user -notlike 'S-1-*') {
        $user = [Security.Principal.NTAccount]::new($user).Translate([Security.Principal.SecurityIdentifier]).Value
    }
    if ($task.Actions.Count -ne 1 -or $task.Actions[0].Execute -ne $expected -or $task.Actions[0].Arguments -or
        $user -ne $State.OwnerSid -or $task.Principal.LogonType -ne 'Interactive' -or $task.Principal.RunLevel -ne 'Limited') {
        throw 'Unexpected agent identity or executable.'
    }
}

function Stop-InstalledRelease($State) {
    Assert-AgentBinding $State
    $null = Assert-ServiceBinding $State
    Stop-VerifiedProcesses $true $true
}

function Stop-VerifiedProcesses([bool]$HaveTask,[bool]$HaveService) {
    if ($HaveTask) { Disable-ScheduledTask -TaskName $taskName -TaskPath '\' | Out-Null }
    if ($HaveService) {
        Invoke-ServiceControl config $serviceName start= disabled
        $controller = Get-Service -Name $serviceName
        if ($controller.Status -ne 'Stopped') {
            $controller.Stop()
            $controller.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(10))
        }
    }
    if ($HaveTask) { Stop-ScheduledTask -TaskName $taskName -TaskPath '\' }
    $end = [DateTime]::UtcNow.AddSeconds(10)
    do {
        $alive = Get-CimInstance Win32_Process -Filter "Name='murmurio-agent.exe' OR Name='murmurio-engine.exe' OR Name='murmurio-stt.exe'" |
            Where-Object { -not $_.ExecutablePath -or $_.ExecutablePath.StartsWith("$applicationRoot\", 'OrdinalIgnoreCase') }
        if (-not $alive) { return }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $end)
    throw 'Guard or workers may still be running. The release remains disabled.'
}
