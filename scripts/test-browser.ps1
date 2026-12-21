#requires -Version 7.4
using namespace System.Security.Cryptography
using namespace System.Management.Automation.Language

# Run by the ignored Rust browser test. No certificate store or installed service.
param([Parameter(Mandatory)][ValidatePattern('\Amurmurio-[0-9a-f]{32}\.localhost\z')][string]$Hostname)
$ErrorActionPreference = 'Stop'
$root = Join-Path $PWD 'fixture'
if (Test-Path -LiteralPath $root) { throw 'Expected a new test directory.' }
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;$sid)")
[IO.FileSystemAclExtensions]::Create([IO.DirectoryInfo]::new($root), $acl)

# As in test-tls.ps1, load the production leaf builder without running its installer.
$errors = $null
$ast = [Parser]::ParseFile((Join-Path $PSScriptRoot 'tls.ps1'), [ref]$null, [ref]$errors)
if ($errors.Count) { throw $errors[0] }
$definitions = $ast.UsingStatements + @($ast.EndBlock.Statements | Where-Object { $_ -is [FunctionDefinitionAst] })
. ([scriptblock]::Create($definitions.Extent.Text -join [Environment]::NewLine))

$key = [ECDsaCng]::new(256)
try {
    $leaf = New-TlsLeaf $Hostname $key
    try {
        [IO.File]::WriteAllBytes((Join-Path $root 'tls-key.der'), $key.ExportPkcs8PrivateKey())
        [IO.File]::WriteAllBytes((Join-Path $root 'tls-cert.der'), $leaf.RawData)
        [IO.File]::WriteAllText((Join-Path $root 'tls-cert.sha256'), $leaf.GetCertHashString([HashAlgorithmName]::SHA256))
        [Convert]::ToBase64String([SHA256]::HashData($key.ExportSubjectPublicKeyInfo()))
    } finally { $leaf.Dispose() }
} finally { $key.Dispose() }
