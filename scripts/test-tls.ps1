#requires -Version 7.4
using namespace System.Security.Cryptography
using namespace System.Security.Cryptography.X509Certificates
using namespace System.Management.Automation.Language

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Load only functions and parameters. Never execute the elevated entry point or open a real store.
$errors = $null
$ast = [Parser]::ParseFile((Join-Path $PSScriptRoot 'tls.ps1'), [ref]$null, [ref]$errors)
if ($errors.Count) { throw $errors[0] }
$definitions = $ast.UsingStatements + @($ast.EndBlock.Statements | Where-Object { $_ -is [FunctionDefinitionAst] })
. ([scriptblock]::Create($definitions.Extent.Text -join [Environment]::NewLine))
$validate = [scriptblock]::Create($ast.ParamBlock.Extent.Text)

function Assert-Rejected([scriptblock]$Check) {
    try { & $Check } catch { return }
    throw "Expected failure from $Check"
}

function Test-Renewal([X509Certificate2]$Old, [ECDsa]$SigningKey) {
    $bytes = $SigningKey.ExportPkcs8PrivateKey()
    try { $SigningKey = Open-TlsKey $bytes } finally { $bytes.Clear() }
    $dir = [IO.Directory]::CreateTempSubdirectory()
    $certPath = Join-Path $dir.FullName 'tls-cert.der'
    $pinPath = Join-Path $dir.FullName 'tls-cert.sha256'
    $journalPath = Join-Path $dir.FullName 'tls-renewal.json'
    $acl = [Security.AccessControl.FileSecurity]::new()
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $acl.SetSecurityDescriptorSddlForm("D:P(A;;FA;;;$sid)")
    $store = [pscustomobject]@{ Certificates=[X509Certificate2Collection]::new(); FailRemove=0 }
    $store | Add-Member ScriptMethod Add { param($item)
        $null = $this.Certificates.Add([X509Certificate2]::new($item.RawData))
    }
    $store | Add-Member ScriptMethod Remove { param($item)
        if ($this.FailRemove -gt 0) {
            $this.FailRemove--
            throw 'Synthetic trust failure'
        }
        $this.Certificates.Remove($item)
        $item.Dispose()
    }
    $oldHash = $Old.GetCertHashString([HashAlgorithmName]::SHA256)
    try {
        $store.Add($unrelated)
        Set-TlsFile $certPath $Old.RawData
        Set-TlsFile $pinPath ([Text.Encoding]::ASCII.GetBytes($oldHash))
        Assert-Rejected { Invoke-TlsRenewal $store $Old $SigningKey $name }
        $store.Add($Old)
        Assert-Rejected { Invoke-TlsRenewal $store $Old $other $name }
        Assert-Rejected { Invoke-TlsRenewal $store $Old $SigningKey 'localhost' }
        $lockedPin = [IO.File]::Open($pinPath, 'Open', 'Read', 'Read')
        try { Assert-Rejected { Invoke-TlsRenewal $store $Old $SigningKey $name } }
        finally { $lockedPin.Dispose() }
        if ((Test-Path -LiteralPath $journalPath) -or $store.Certificates.Count -ne 2 -or
            (Get-FileHash -LiteralPath $certPath).Hash -cne $oldHash) { throw 'Failed to undo partial file swap.' }
        $store.FailRemove = 1
        Assert-Rejected { Invoke-TlsRenewal $store $Old $SigningKey $name }
        if ($store.FailRemove -or $store.Certificates.Count -ne 2 -or -not (Find-TlsLeaf $store.Certificates $Old) -or
            (Test-Path -LiteralPath $journalPath) -or (Get-FileHash -LiteralPath $certPath).Hash -cne $oldHash -or
            [IO.File]::ReadAllText($pinPath) -cne $oldHash) { throw 'Failed to roll back renewal.' }

        if ($Old.NotAfter -gt [DateTime]::Now) {
            Invoke-TlsRenewal $store $Old $SigningKey $name
            $new = Read-TlsLeaf ([IO.File]::ReadAllBytes($certPath))
        } else {
            # Interrupt both commit and rollback. Resume from a split certificate and fingerprint.
            $store.FailRemove = 2
            Assert-Rejected { Invoke-TlsRenewal $store $Old $SigningKey $name }
            if ($store.FailRemove -or $store.Certificates.Count -ne 3) { throw 'Missing pending renewal.' }
            $pending = [IO.File]::ReadAllText($journalPath) | ConvertFrom-Json
            $new = Read-TlsLeaf ([Convert]::FromBase64String($pending.After))
        }
        try {
            if (Test-Path -LiteralPath $journalPath) {
                Set-TlsFile $certPath $new.RawData
                Assert-Rejected { Invoke-TlsRenewal $store $unrelated $SigningKey $name -Resume }
                Assert-Rejected { Invoke-TlsRenewal $store $new $other $name -Resume }
                Invoke-TlsRenewal $store $new $SigningKey $name -Resume
            }
            Invoke-TlsRenewal $store $new $SigningKey $name
            Assert-TlsLeaf $new $name ([IO.File]::ReadAllText($pinPath))
            Assert-TlsKey $new $SigningKey
            if ((Test-Path -LiteralPath $journalPath) -or $store.Certificates.Count -ne 2 -or
                -not (Find-TlsLeaf $store.Certificates $unrelated) -or -not (Find-TlsLeaf $store.Certificates $new) -or
                (Get-FileHash -LiteralPath $certPath).Hash -cne $new.GetCertHashString([HashAlgorithmName]::SHA256)) {
                throw 'Renewal retry changed identity or trust.'
            }
        } finally { $new.Dispose() }
    } finally {
        $SigningKey.Dispose()
        foreach ($item in $store.Certificates) { $item.Dispose() }
        foreach ($file in $certPath,$pinPath,$journalPath) { [IO.File]::Delete($file) }
        $dir.Delete()
    }
}

$name = 'murmurio-' + [Guid]::NewGuid().ToString('N') + '.localhost'
& $validate Install $name service root
& $validate Renew $name service root
Assert-Rejected { & $validate Install 'localhost' service root }
Assert-Rejected { & $validate Install "$name.evil" service root }
Assert-Rejected { & $validate Install "$name`n" service root }

$key = [ECDsaCng]::new(256)
$other = [ECDsaCng]::new(256)
$leaf = New-TlsLeaf $name $key
$unrelated = New-TlsLeaf $name $other
try {
    $pin = $leaf.GetCertHashString([HashAlgorithmName]::SHA256)
    Assert-TlsLeaf $leaf $name $pin
    $eku = $leaf.Extensions['2.5.29.37'].EnhancedKeyUsages
    $san = $leaf.Extensions['2.5.29.17']
    if ($leaf.HasPrivateKey -or $leaf.Extensions['2.5.29.19'].CertificateAuthority -or
        $leaf.Extensions['2.5.29.15'].KeyUsages -ne 'DigitalSignature' -or
        $eku.Count -ne 1 -or $eku[0].Value -ne '1.3.6.1.5.5.7.3.1' -or
        ($san.EnumerateDnsNames() -join ',') -cne $name -or @($san.EnumerateIPAddresses()).Count) {
        throw 'Expected one DNS SAN and server authentication only.'
    }
    Assert-Rejected { Assert-TlsLeaf $unrelated $name $pin -AllowExpired }
    Assert-Rejected { Assert-TlsLeaf $leaf 'localhost' $pin }
    foreach ($invalid in 'ca','extra-san','expired','expiring') {
        $request = [CertificateRequest]::new("CN=$name", $key, [HashAlgorithmName]::SHA256)
        $extensions = @(Get-TlsExtensions $name)
        $now = [DateTimeOffset]::UtcNow
        $expires = $now.AddDays(1)
        switch ($invalid) {
            'ca' { $extensions[0] = [X509BasicConstraintsExtension]::new($true, $false, 0, $true) }
            'extra-san' {
                $san = [SubjectAlternativeNameBuilder]::new()
                $san.AddDnsName($name)
                $san.AddDnsName('localhost')
                $extensions[3] = $san.Build()
            }
            'expired' { $expires = $now.AddDays(-1) }
        }
        foreach ($extension in $extensions) { $request.CertificateExtensions.Add($extension) }
        $signed = $request.CreateSelfSigned($now.AddDays(-2), $expires)
        $bad = [X509Certificate2]::new($signed.RawData)
        try {
            $hash = $bad.GetCertHashString([HashAlgorithmName]::SHA256)
            if ($invalid -in 'expired','expiring') { Test-Renewal $bad $key }
            if ($invalid -eq 'expiring') { continue }
            Assert-Rejected { Assert-TlsLeaf $bad $name $hash }
            if ($invalid -eq 'expired') { Assert-TlsLeaf $bad $name $hash -AllowExpired }
            else { Assert-Rejected { Assert-TlsLeaf $bad $name $hash -AllowExpired } }
        } finally {
            $bad.Dispose()
            $signed.Dispose()
        }
    }
    $bytes = $key.ExportPkcs8PrivateKey()
    try { $imported = Open-TlsKey $bytes } finally { $bytes.Clear() }
    try {
        Assert-TlsKey $leaf $imported
        Assert-Rejected { Assert-TlsKey $unrelated $imported }
    } finally { $imported.Dispose() }

    $peers = [X509Certificate2Collection]::new()
    $null = $peers.Add($unrelated)
    if (Find-TlsLeaf $peers $leaf) { throw 'Selected an unrelated certificate with the same subject.' }
    $null = $peers.Add($leaf)
    $peers.Remove((Find-TlsLeaf $peers $leaf))
    if ((Find-TlsLeaf $peers $leaf) -or $peers.Count -ne 1 -or $peers[0].Thumbprint -ne $unrelated.Thumbprint) {
        throw 'Unexpected certificate removal.'
    }

    $dir = [IO.Directory]::CreateTempSubdirectory()
    $path = Join-Path $dir.FullName 'public.der'
    try {
        $acl = [Security.AccessControl.FileSecurity]::new()
        $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $acl.SetSecurityDescriptorSddlForm("D:P(A;;FA;;;$sid)")
        Write-TlsFile $path $leaf.RawData $acl
        Assert-Rejected { Write-TlsFile $path $unrelated.RawData $acl }
        if ((Get-FileHash -LiteralPath $path).Hash -cne $pin -or
            (Get-Acl -LiteralPath $path).GetSecurityDescriptorSddlForm('Access') -cne $acl.GetSecurityDescriptorSddlForm('Access')) {
            throw 'A protected file was overwritten or its ACL changed.'
        }
    } finally {
        [IO.File]::Delete($path)
        $dir.Delete()
    }
} finally {
    $leaf.Dispose()
    $unrelated.Dispose()
    $key.Dispose()
    $other.Dispose()
}
Write-Output 'TLS leaf, key, pin, protected file, isolated trust selection and renewal rollback checks passed.'
