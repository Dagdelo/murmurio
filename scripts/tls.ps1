#requires -Version 7.4
#requires -RunAsAdministrator
using namespace System.Security.Cryptography
using namespace System.Security.Cryptography.X509Certificates

[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Install','Verify','Renew','Uninstall')][string]$Action,
    [Parameter(Mandatory)][ValidatePattern('\Amurmurio-[0-9a-f]{32}\.localhost\z', Options='None')][string]$Hostname,
    [Parameter(Mandatory)][string]$ServiceSid,
    [Parameter(Mandatory)][string]$ConfigRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-TlsExtensions([string]$Name) {
    $san = [SubjectAlternativeNameBuilder]::new()
    $san.AddDnsName($Name)
    $usage = [OidCollection]::new()
    $null = $usage.Add([Oid]::new('1.3.6.1.5.5.7.3.1'))
    [X509BasicConstraintsExtension]::new($false, $false, 0, $true)
    [X509KeyUsageExtension]::new('DigitalSignature', $true)
    [X509EnhancedKeyUsageExtension]::new($usage, $false)
    $san.Build()
}

function New-TlsLeaf([string]$Name, [ECDsa]$Key) {
    $request = [CertificateRequest]::new("CN=$Name", $Key, [HashAlgorithmName]::SHA256)
    foreach ($extension in Get-TlsExtensions $Name) { $request.CertificateExtensions.Add($extension) }
    $now = [DateTimeOffset]::UtcNow
    # Sign directly so the public leaf never acquires a private key handle.
    $signer = [X509SignatureGenerator]::CreateForECDsa($Key)
    $request.Create($request.SubjectName, $signer, $now.AddMinutes(-5), $now.AddDays(365), [RandomNumberGenerator]::GetBytes(16))
}

function Assert-TlsLeaf([X509Certificate2]$Leaf, [string]$Name, [string]$Pin, [switch]$AllowExpired) {
    $expected = @(Get-TlsExtensions $Name)
    if ($Leaf.HasPrivateKey -or $Leaf.GetCertHashString([HashAlgorithmName]::SHA256) -cne $Pin -or
        $Leaf.Subject -cne "CN=$Name" -or $Leaf.Issuer -cne $Leaf.Subject -or
        $Leaf.Extensions.Count -ne $expected.Count) {
        throw 'The dashboard certificate differs from the installation identity.'
    }
    foreach ($extension in $expected) {
        $actual = $Leaf.Extensions[$extension.Oid.Value]
        if (-not $actual -or $extension.Critical -ne $actual.Critical -or
            -not [Linq.Enumerable]::SequenceEqual[byte]($extension.RawData, $actual.RawData)) {
            throw 'Invalid dashboard certificate usage or DNS name.'
        }
    }
    $now = [DateTime]::Now
    if (-not $AllowExpired -and ($Leaf.NotBefore -gt $now -or $Leaf.NotAfter -le $now)) {
        throw 'The dashboard certificate is outside its validity period. Check the clock or run windows-repair.ps1 -RenewCertificate.'
    }
}

function Open-TlsKey([byte[]]$Bytes) {
    $cng = [CngKey]::Import($Bytes, [CngKeyBlobFormat]::Pkcs8PrivateBlob)
    try { [ECDsaCng]::new($cng) } finally { $cng.Dispose() }
}

function Assert-TlsKey([X509Certificate2]$Leaf, [ECDsa]$Key) {
    if ($Key.KeySize -ne 256 -or -not [Linq.Enumerable]::SequenceEqual[byte](
        $Leaf.PublicKey.ExportSubjectPublicKeyInfo(), $Key.ExportSubjectPublicKeyInfo())) {
        throw 'The dashboard private key does not match the certificate.'
    }
}

function Find-TlsLeaf([X509Certificate2Collection]$Certificates, [X509Certificate2]$Leaf) {
    $found = $Certificates.Find('FindByThumbprint', $Leaf.Thumbprint, $false)
    if ($found.Count -eq 0) { return }
    if ($found.Count -ne 1 -or $found[0].HasPrivateKey -or
        -not [Linq.Enumerable]::SequenceEqual[byte]($found[0].RawData, $Leaf.RawData)) {
        throw 'Unexpected certificate in LocalMachine\TrustedPeople.'
    }
    $found[0]
}

function Write-TlsFile([string]$Path, [byte[]]$Bytes, [Security.AccessControl.FileSecurity]$Acl) {
    $stream = [IO.FileSystemAclExtensions]::Create([IO.FileInfo]::new($Path), 'CreateNew', 'Write', 'None', 4096, 'WriteThrough', $Acl)
    try {
        try {
            $stream.Write($Bytes, 0, $Bytes.Length)
            $stream.Flush($true)
        } finally { $stream.Dispose() }
    } catch {
        [IO.File]::Delete($Path)
        throw
    }
}

function Read-TlsLeaf([byte[]]$Der) {
    if ([X509Certificate2]::GetCertContentType($Der) -ne 'Cert') { throw 'Invalid certificate format.' }
    $leaf = [X509Certificate2]::new($Der)
    if (-not [Linq.Enumerable]::SequenceEqual[byte]($Der, $leaf.RawData)) {
        $leaf.Dispose()
        throw 'Expected exactly one DER certificate.'
    }
    $leaf
}

function Set-TlsFile([string]$Path, [byte[]]$Bytes, [bool]$Replace = $true) {
    if ($Replace -and [IO.File]::Exists($Path) -and
        [Linq.Enumerable]::SequenceEqual[byte]([IO.File]::ReadAllBytes($Path), $Bytes)) { return }
    $temp = "$Path.$([Guid]::NewGuid().ToString('N'))"
    Write-TlsFile $temp $Bytes $acl
    try { [IO.File]::Move($temp, $Path, $Replace) }
    finally { [IO.File]::Delete($temp) }
}

function Set-TlsIdentity($Store, [X509Certificate2]$Target, [X509Certificate2]$Previous) {
    if (-not (Find-TlsLeaf $Store.Certificates $Target)) { $Store.Add($Target) }
    if (-not (Find-TlsLeaf $Store.Certificates $Target)) { throw 'Could not trust the selected leaf.' }
    Set-TlsFile $certPath $Target.RawData
    Set-TlsFile $pinPath ([Text.Encoding]::ASCII.GetBytes($Target.GetCertHashString([HashAlgorithmName]::SHA256)))
    $retired = Find-TlsLeaf $Store.Certificates $Previous
    if ($retired) { $Store.Remove($retired) }
    if (Find-TlsLeaf $Store.Certificates $Previous) { throw 'The retired leaf is still trusted.' }
}

function Invoke-TlsRenewal($Store, [X509Certificate2]$Current, [ECDsa]$Key, [string]$Name, [switch]$Resume) {
    if ($Current.NotBefore -gt [DateTime]::Now) { throw 'The installed leaf is not yet valid. Check the system clock.' }
    $pin = [IO.File]::ReadAllText($pinPath)
    $before = $after = $null
    try {
        if ($Resume) {
            # A crash can leave the certificate and pin on opposite sides of the swap.
            $journal = [IO.File]::ReadAllText($journalPath) | ConvertFrom-Json
            $before = Read-TlsLeaf ([Convert]::FromBase64String($journal.Before))
            $after = Read-TlsLeaf ([Convert]::FromBase64String($journal.After))
            $hashes = foreach ($candidate in $before,$after) {
                $hash = $candidate.GetCertHashString([HashAlgorithmName]::SHA256)
                Assert-TlsLeaf $candidate $Name $hash -AllowExpired
                Assert-TlsKey $candidate $Key
                $hash
            }
            if ($hashes[0] -ceq $hashes[1] -or $pin -cnotin $hashes -or
                $Current.GetCertHashString([HashAlgorithmName]::SHA256) -cnotin $hashes -or
                -not ((Find-TlsLeaf $Store.Certificates $before) -or (Find-TlsLeaf $Store.Certificates $after))) {
                throw 'Renewal record differs from the installed identity.'
            }
        } else {
            Assert-TlsLeaf $Current $Name $pin -AllowExpired
            Assert-TlsKey $Current $Key
            if (-not (Find-TlsLeaf $Store.Certificates $Current)) { throw 'Missing trust for installed leaf.' }
            if ($Current.NotAfter -gt [DateTime]::Now.AddDays(30)) { return }
            $before = $Current
            $after = New-TlsLeaf $Name $Key
            $journal = @{ Before=[Convert]::ToBase64String($before.RawData); After=[Convert]::ToBase64String($after.RawData) }
            Set-TlsFile $journalPath ([Text.Encoding]::ASCII.GetBytes(($journal | ConvertTo-Json -Compress))) $false
        }
        try {
            Assert-TlsLeaf $after $Name ($after.GetCertHashString([HashAlgorithmName]::SHA256))
            Set-TlsIdentity $Store $after $before
        } catch {
            Set-TlsIdentity $Store $before $after
            [IO.File]::Delete($journalPath)
            throw
        }
        [IO.File]::Delete($journalPath)
    } finally {
        if ($before -and -not [object]::ReferenceEquals($before, $Current)) { $before.Dispose() }
        if ($after) { $after.Dispose() }
    }
}

$signature = Get-AuthenticodeSignature -LiteralPath $PSCommandPath
$common = Join-Path $PSScriptRoot 'windows-common.ps1'
$library = Get-AuthenticodeSignature -LiteralPath $common
if ($signature.Status -ne 'Valid' -or $library.Status -ne 'Valid' -or
    $signature.SignerCertificate.Thumbprint -ne $library.SignerCertificate.Thumbprint) {
    throw 'This operation requires signed release scripts from the same publisher.'
}
$requestedRoot = $ConfigRoot
$requestedSid = $ServiceSid
. $common
if ($requestedRoot -ne $configRoot -or $requestedSid -ne $serviceSid) { throw 'Unexpected TLS installation path or service SID.' }
Assert-ProtectedDirectory $configRoot -Private

$certPath = Join-Path $configRoot 'tls-cert.der'
$keyPath = Join-Path $configRoot 'tls-key.der'
$pinPath = Join-Path $configRoot 'tls-cert.sha256'
$journalPath = Join-Path $configRoot 'tls-renewal.json'
if ((Test-Path -LiteralPath $journalPath) -and $Action -ne 'Renew') {
    throw 'Interrupted TLS renewal. Retry with explicit certificate renewal approval.'
}
$acl = [Security.AccessControl.FileSecurity]::new()
$acl.SetSecurityDescriptorSddlForm("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;$serviceSid)")
$present = @($certPath, $keyPath, $pinPath, $journalPath | Where-Object { Test-Path -LiteralPath $_ })
if ($present.Count -eq 0) {
    if ($Action -ne 'Install') { throw 'Missing TLS installation.' }
    $key = [ECDsaCng]::new(256)
    try {
        $leaf = New-TlsLeaf $Hostname $key
        $written = @()
        try {
            $bytes = $key.ExportPkcs8PrivateKey()
            try { Write-TlsFile $keyPath $bytes $acl } finally { $bytes.Clear() }
            $written += $keyPath
            Write-TlsFile $certPath $leaf.RawData $acl
            $written += $certPath
            Write-TlsFile $pinPath ([Text.Encoding]::ASCII.GetBytes($leaf.GetCertHashString([HashAlgorithmName]::SHA256))) $acl
        } catch {
            foreach ($path in $written) { [IO.File]::Delete($path) }
            throw
        } finally { $leaf.Dispose() }
    } finally { $key.Dispose() }
    $present = @($certPath, $keyPath, $pinPath)
}

foreach ($path in $present) {
    Assert-LocalPath $path
    $actual = Get-Acl -LiteralPath $path
    if ($actual.GetSecurityDescriptorSddlForm('Owner,Access') -cne $acl.GetSecurityDescriptorSddlForm('Owner,Access')) {
        throw "Unexpected TLS file permissions for $path."
    }
}
if ($certPath -notin $present -or $pinPath -notin $present -or ($keyPath -notin $present -and $Action -ne 'Uninstall')) {
    throw 'Incomplete TLS installation. Refusing to replace or adopt existing files.'
}
$leaf = $null
$store = [X509Store]::new('TrustedPeople','LocalMachine')
$key = $lock = $null
try {
    if ($keyPath -in $present) {
        # Serialize renewals on the unchanged key, even while replacing both public files.
        $lock = [IO.File]::Open($keyPath, 'Open', 'Read', 'None')
        $bytes = [byte[]]::new($lock.Length)
        try {
            $lock.ReadExactly($bytes, 0, $bytes.Length)
            $key = Open-TlsKey $bytes
        } finally { $bytes.Clear() }
    }
    $leaf = Read-TlsLeaf ([IO.File]::ReadAllBytes($certPath))
    $flags = switch ($Action) {
        'Install' { 'ReadWrite' }
        'Verify' { 'OpenExistingOnly,ReadOnly' }
        default { 'OpenExistingOnly,ReadWrite' }
    }
    $store.Open($flags)
    if ($Action -eq 'Renew') {
        if ((Get-Service -Name $serviceName).Status -ne 'Stopped') { throw 'Stop the service before renewing TLS.' }
        Invoke-TlsRenewal $store $leaf $key $Hostname -Resume:($journalPath -in $present)
        return
    }
    Assert-TlsLeaf $leaf $Hostname ([IO.File]::ReadAllText($pinPath)) -AllowExpired:($Action -eq 'Uninstall')
    if ($key) { Assert-TlsKey $leaf $key }
    if ($Action -eq 'Verify' -and $leaf.NotAfter -le [DateTime]::Now.AddDays(30)) {
        Write-Warning "The dashboard certificate expires $($leaf.NotAfter). Run windows-repair.ps1 -RenewCertificate."
    }
    $trusted = Find-TlsLeaf $store.Certificates $leaf
    if ($Action -eq 'Uninstall') {
        if ($trusted) { $store.Remove($trusted) }
        if (Find-TlsLeaf $store.Certificates $leaf) { throw 'Dashboard certificate trust remains.' }
        # Retain the public certificate and fingerprint with the preserved installation settings.
        if ($lock) {
            $lock.Dispose()
            [IO.File]::Delete($keyPath)
        }
    } else {
        if ($Action -eq 'Install' -and -not $trusted) { $store.Add($leaf) }
        if (-not (Find-TlsLeaf $store.Certificates $leaf)) { throw 'Dashboard certificate trust is missing.' }
    }
} finally {
    if ($key) { $key.Dispose() }
    if ($lock) { $lock.Dispose() }
    $store.Dispose()
    if ($leaf) { $leaf.Dispose() }
}
