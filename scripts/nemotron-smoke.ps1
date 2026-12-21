#requires -Version 7.2
[CmdletBinding()]
param([switch]$Fetch, [switch]$Cuda, [string]$Root = 'D:\murmurio-build\nemotron-lab')

$ErrorActionPreference = 'Stop'
$Root = [IO.Path]::TrimEndingDirectorySeparator($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Root))
$stage = Join-Path $Root ([guid]::NewGuid().ToString())
$locks = [Collections.Generic.List[IO.FileStream]]::new()
$backend = if ($Cuda) { 'cuda' } else { 'cpu' }
$sdk = "nemo-speech-0.3.1-windows-x86_64-$backend"

function Confirm-LabInput($Name, $Bytes, $Hash, $Url) {
    $path = Join-Path $Root $Name
    if (!(Test-Path -LiteralPath $path)) {
        if (!$Fetch) { throw "Missing $Name. Run once with -Fetch." }
        $part = Join-Path $stage "$Name.part"
        curl.exe --disable --fail --silent --show-error --location --proto '=https' --max-time 600 --max-filesize $Bytes -o $part $Url
        if ($LASTEXITCODE -or (Get-FileHash -LiteralPath $part).Hash -ne $Hash) {
            throw "Download failed verification for $Name"
        }
        [IO.File]::Move($part, $path)
    }
    $file = [IO.File]::OpenRead($path)
    $locks.Add($file)
    if ($file.Length -ne $Bytes -or (Get-FileHash -InputStream $file).Hash -ne $Hash) {
        throw "Size or SHA-256 mismatch for $Name"
    }
}

New-Item -ItemType Directory -Path $stage | Out-Null
try {
    $release = "https://github.com/NVIDIA/NeMo-Speech.cpp/releases/download/v0.3.1/$sdk.zip"
    if ($Cuda) {
        Confirm-LabInput cuda.zip 508634333 'bb10ec6dc4bbc0b385a3a8c104ec85e64453a66b55ed1b7634fb978ea3844279' $release
    } else {
        Confirm-LabInput cpu.zip 8704456 '18b422adc6866fcc0778c6505a5ea0bd5d4e10e4916cde6b8687b63ac25ae3c8' $release
    }
    Confirm-LabInput asr.gguf 742090464 '3fc991d3badad7277c11030a7519832cddaf2057aafed6d4b25147e953a070b1' 'https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b/resolve/ea30d66debe3740a08b573244286791d423d6b3e/nemotron-3.5-asr-streaming-0.6b.q8_0.gguf'
    Confirm-LabInput diar.gguf 107012128 '08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1' 'https://huggingface.co/nvidia/Nemotron-3-Diarization/resolve/52a432672732425e4c19765b9fec9b5810e6f4ba/Nemotron-3-Diarization.q8_0.gguf'
    Confirm-LabInput jfk.wav 352078 '59dfb9a4acb36fe2a2affc14bacbee2920ff435cb13cc314a08c13f66ba7860e' 'https://raw.githubusercontent.com/ggml-org/whisper.cpp/d1be6fde11ac6e0407606b4e42fe72d34add8037/samples/jfk.wav'

    $dlls = 'ggml', 'ggml-base', 'ggml-cpu', 'llama', 'llama-common', 'nemo_speech_asr',
            'nemo_speech_asr_c', 'nemo_speech_speechlm', 'msvcp140', 'vcomp140', 'vcruntime140', 'vcruntime140_1'
    if ($Cuda) { $dlls += 'ggml-cuda', 'cublas64_13', 'cublasLt64_13' }
    $entries = @('include/nemo_speech/asr.h', 'include/nemo_speech/diar.h', 'lib/nemo_speech_asr_c.lib')
    $entries += $dlls | ForEach-Object { "bin/$_.dll" }
    $zip = [IO.Compression.ZipFile]::OpenRead("$Root\$backend.zip")
    try {
        foreach ($entry in $entries) {
            $dest = Join-Path $stage ($entry -replace '^bin/', '')
            [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($dest)) | Out-Null
            [IO.Compression.ZipFileExtensions]::ExtractToFile($zip.GetEntry("$sdk/$entry"), $dest)
        }
    } finally { $zip.Dispose() }
    Copy-Item -LiteralPath "$Root\jfk.wav", "$PSScriptRoot\..\reference\nemotron\smoke.cpp" -Destination $stage

    Push-Location -LiteralPath $stage
    try {
        cmd.exe /d /c 'call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul && cl.exe /nologo /std:c++17 /EHsc /W4 /O2 /Iinclude smoke.cpp lib\nemo_speech_asr_c.lib'
        if ($LASTEXITCODE) { throw 'MSVC build failed' }
    } finally { Pop-Location }

    $extra = Get-ChildItem -LiteralPath $stage -Filter '*.dll' | Where-Object BaseName -NotIn $dlls
    if ($extra) { throw 'Unexpected DLL in the worker directory' }
    foreach ($profile in '1', '0', '3', 'diar') {
        $info = [Diagnostics.ProcessStartInfo]::new("$stage\smoke.exe", "$profile $backend")
        $info.WorkingDirectory = $stage
        $null = $info.Environment.Remove('GGML_BACKEND_PATH')
        $info.Environment['PATH'] = [Environment]::SystemDirectory
        $info.Environment['OMP_NUM_THREADS'] = '4'
        $info.RedirectStandardError = $true
        $info.RedirectStandardInput = $info.RedirectStandardOutput = $Cuda.IsPresent
        $process = [Diagnostics.Process]::Start($info)
        try {
            $diagnostics = $process.StandardError.ReadToEndAsync()
            if ($Cuda) {
                $output = $process.StandardOutput.ReadToEndAsync()
                if (!$output.Wait(120000)) { throw "CUDA output timeout for $profile" }
                $output.Result.TrimEnd()
                if ($process.HasExited) { throw "CUDA worker exited early. $($diagnostics.GetAwaiter().GetResult())" }
                $counters = [Diagnostics.PerformanceCounterCategory]::new('GPU Engine').ReadCategory()
                $active = $counters['Running Time'].Values | Where-Object {
                    $_.InstanceName -like "pid_$($process.Id)_*" -and $_.RawValue -gt 0 -and
                        $_.InstanceName -match '_engtype_(Compute|3D)'
                }
                $process.StandardInput.Close()
                if (!$active) { throw "No GPU compute or 3D activity for $profile" }
                $active | Select-Object InstanceName, RawValue | Format-Table
            }
            if (!$process.WaitForExit(120000)) { throw "Timeout for $profile" }
            $log = $diagnostics.GetAwaiter().GetResult().TrimEnd()
            if ($log) { $log }
            if ($process.ExitCode) { throw "Profile $profile failed with exit $($process.ExitCode)" }
            $expected = if ($Cuda) { 'CUDA0' } else { 'CPU' }
            if ($profile -ne 'diar' -and $log -notmatch "\bhead=rnnt backend=$expected\b") {
                throw "Missing SDK backend confirmation for $profile"
            }
        } finally {
            if (!$process.HasExited) { $process.Kill($true); $process.WaitForExit() }
            $process.Dispose()
        }
    }
} finally {
    foreach ($file in $locks) { $file.Dispose() }
    if ([IO.Path]::GetDirectoryName($stage) -eq $Root) {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}
