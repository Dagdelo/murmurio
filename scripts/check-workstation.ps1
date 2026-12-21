#requires -Version 7.4
# Runs from the disposable local Windows mirror populated by scripts/win-cargo.sh.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageRoot,
    [Parameter(Mandatory)][string]$EdgePath
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Invoke-Cargo {
    & "$PSScriptRoot\win-cargo.cmd" @args
    if ($LASTEXITCODE) { throw "Cargo failed with $LASTEXITCODE." }
}

$repo = Split-Path $PSScriptRoot
if ($repo -ne 'D:\murmurio-build\repo') { throw 'Run the Windows checks from D:\murmurio-build\repo.' }
if (-not (Test-Path -LiteralPath $EdgePath -PathType Leaf)) { throw 'Supply a Windows Edge executable.' }
if (Test-Path -LiteralPath $PackageRoot) { throw 'Use a fresh output path.' }
$priorBrowser = $env:MURMURIO_BROWSER
Push-Location -LiteralPath $repo
try {
    node -e "require.resolve('playwright-core')"
    $build = @('--locked','--workspace','--no-default-features','--features','murmurio-engine/service')
    Invoke-Cargo clippy @build --all-targets '--' -D warnings
    Invoke-Cargo test @build
    Invoke-Cargo test --locked --release -p murmurio-store week_of_metrics '--' --ignored --nocapture
    & "$PSScriptRoot\test-tls.ps1"
    & "$PSScriptRoot\windows-test.ps1"
    & "$PSScriptRoot\test-package.ps1"
    foreach ($browser in @('', $EdgePath)) {
        $env:MURMURIO_BROWSER = $browser
        if ($browser) { node dashboard/tests/browser.cjs $browser }
        else { node dashboard/tests/browser.cjs }
        Invoke-Cargo test --locked -p murmurio-service https_dashboard '--' --ignored --nocapture
    }

    Invoke-Cargo build @build --release
    $kit = & "$PSScriptRoot\package.ps1" -PackageRoot $PackageRoot -Development
    & "$PSScriptRoot\verify-package.ps1" -PackageRoot $kit.PackageRoot -ExpectedSha256 $kit.ManifestSha256 -Development
    $clip = 'D:\murmurio-build\native\build\_deps\whisper-src\samples\jfk.wav'
    if ((Get-FileHash -LiteralPath $clip).Hash -ne '59dfb9a4acb36fe2a2affc14bacbee2920ff435cb13cc314a08c13f66ba7860e') {
        throw 'The public replay fixture is missing or has changed.'
    }
    $events = & "$($kit.PackageRoot)\murmurio-engine.exe" replay $kit.PackageRoot $clip --dual |
        ForEach-Object { $_ | ConvertFrom-Json }
    if ($LASTEXITCODE) { throw 'The packaged replay failed.' }
    $ready = @($events | Where-Object type -eq ready)
    $errors = @($events | Where-Object { $_.type -in 'gap','restart','fault' })
    if ($ready.Count -ne 1 -or $ready[0].backend -ne 'cuda' -or $errors.Count) {
        throw 'Expected uninterrupted CUDA replay.'
    }
    $finals = @($events | Where-Object type -eq final)
    foreach ($slot in 0,1) {
        $rows = @($finals | Where-Object { $_.key.slot -eq $slot })
        if ($rows.Count -ne 4 -or ($rows.text -join ' ') -notmatch 'country') {
            throw "Incomplete public replay on slot $slot."
        }
        foreach ($row in $rows) {
            if (($row.words.text -join ' ') -cne $row.text -or $null -eq $row.first_final_ms) {
                throw 'Inconsistent final text, words or timing.'
            }
        }
    }
    Write-Output $kit
} finally {
    Pop-Location
    $env:MURMURIO_BROWSER = $priorBrowser
}
