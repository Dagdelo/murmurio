# Nemotron on Windows

## Local streaming kit

The optional foreground engine uses the pinned NeMo-Speech.cpp 0.3.1 CUDA runtime and the Q8 streaming model below. Run the [normal Windows builds and desktop setup](../../README.md#reproduce-the-windows-build) first. Build the CPU sidecar from this revision, even when a previous CPU build exists. The new `--vad-only` mode loads Silero without a Whisper decoder.

```sh
scripts/whisper.sh cpu
scripts/win-cargo.sh build --release --locked -p murmurio-engine --no-default-features --features service
```

Close the foreground app and run this from PowerShell. Omit `-Fetch` when the CUDA SDK archive, ASR model and JFK WAV are already cached. Staging requires a fresh `nemotron` subdirectory and refuses to replace an existing kit.

```powershell
Set-Location D:\murmurio-build\repo
$app = Join-Path $env:LOCALAPPDATA 'MurmurIO Test'
.\scripts\nemotron-smoke.ps1 -Cuda -Fetch -StageFor $app
```

The launcher checks the input hashes, compiles the [RNNT worker](../../native/nemotron/worker.cpp) and runs a two-stream replay of the public clip before moving the files into place. The app checks the two native inventories and weights at startup and load. Test kits are unsigned and intended for local use. Keep the SDK notices in the kit. Use the current app's model selector to return to Whisper. Older executables may reject new settings or metric names.

Both recognizers use the same 16 kHz capture clock, 300 ms silence rule and Silero speech boundaries. The separate CPU process keeps the two ggml runtimes isolated. Each Nemotron source has its own stream per turn, with an English or Brazilian Portuguese language code. The host sends cumulative windows. The worker checks the prefix and submits only new samples to RNNT. A final drains the stream once. A worker restart rebuilds an open turn from buffered audio. The current RNNT SDK reports placeholder word confidences, so the dashboard omits those word details.

The optional glossary goes to the worker in a versioned LOAD extension on stdin. Each language supplies at most 100 phrases. Nemotron uses a boost of 2.5, within the [documented RNNT range](https://github.com/NVIDIA/NeMo-Speech.cpp/blob/v0.3.1/docs/asr/configuration.md#word-boosting). The runtime checks the SDK version, its CUDA startup diagnostic and GPU activity from the worker process before reporting readiness. Failure leaves capture paused in the local test. Select Whisper or reopen the app to retry.

## Offline smoke test

This optional [milestone F experiment](../../docs/plan/qualification.md) reads only the pinned 11-second public JFK clip. The [launcher](../../scripts/nemotron-smoke.ps1) builds a disposable [C++ worker](smoke.cpp) for Windows x64. It never starts a server, captures audio, writes transcripts or changes MurmurIO settings.

## Reproduce

Use PowerShell 7.2+, curl.exe and Visual Studio 2022 Build Tools with the C++ workload in the default location. From a local Windows checkout run these commands. For a WSL checkout, copy only `scripts/nemotron-smoke.ps1` and `reference/nemotron/smoke.cpp` to the same relative paths on a local Windows drive first.

```powershell
.\scripts\nemotron-smoke.ps1 -Fetch
.\scripts\nemotron-smoke.ps1
.\scripts\nemotron-smoke.ps1 -Cuda -Fetch
.\scripts\nemotron-smoke.ps1 -Cuda
```

The last two commands require an NVIDIA driver compatible with CUDA 13 and readable Windows GPU Engine counters. CPU is the default. Only `-Fetch` allows downloads. It fetches missing artifacts and runs the test. Each invocation verifies sizes and SHA-256 before extraction or inference. A mismatch stops the run and preserves the suspect input for inspection.

The cache defaults to `D:\murmurio-build\nemotron-lab`. Pass `-Root` to use another trusted local directory. Both profiles together keep 1,366,793,459 bytes across `cpu.zip`, `cuda.zip`, `asr.gguf`, `diar.gguf` and `jfk.wav`. The launcher extracts only the ASR headers, import library and required DLLs to a fresh directory. The ASR C ABI imports SpeechLM and llama libraries. The script removes its build directory on exit.

## Inputs

- NVIDIA [NeMo-Speech.cpp v0.3.1](https://github.com/NVIDIA/NeMo-Speech.cpp/releases/tag/v0.3.1), commit `abb0523d8c9cd47737ebf0f6cbe389e5537ff0f8`, llama.cpp `bd4f514db14d87fded667787a7a963bfbaa98e89`. I checked the Windows x64 CPU and CUDA ZIP hashes against the published release digests. Each archive includes Apache 2.0, NOTICE and third-party notices under `share/licenses/nemo-speech`. CUDA includes its own cuBLAS DLLs.
- NVIDIA [Nemotron 3.5 ASR Streaming 0.6B Q8](https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b/tree/ea30d66debe3740a08b573244286791d423d6b3e) and [Nemotron 3 Diarization Q8](https://huggingface.co/nvidia/Nemotron-3-Diarization/tree/52a432672732425e4c19765b9fec9b5810e6f4ba). Both model cards specify [OpenMDW 1.1](https://openmdw.ai/license/1-1/). ASR records this in `license_name` with `license: other`. Diarization records it directly in `license`. I matched both SHA-256 values to the LFS metadata for those revisions.
- The [whisper.cpp JFK WAV](../whisper/README.md) is mono 16 kHz PCM16. The worker converts each sample to float32 and submits the entire clip without pacing, VAD or native endpointing. The [distribution review](../../docs/plan/engine.md#distribution-boundary) remains open. Keep the downloaded files local.

## Single replay on 21 December 2026

Windows 11, RTX 4090, driver 616.56, four OpenMP threads. Each profile runs in a fresh process. Audio time counts samples pushed when the first nonempty interim appeared. Wall time runs from the first push through first text or the final drain. It excludes model loading. These observations cannot establish live latency or relative quality.

| RNNT right context | Push | First audio | CPU first / drain | CUDA first / drain | Partials |
|---|---:|---:|---:|---:|---:|
| 1 | 160 ms | 1,120 ms | 411 / 2,578 ms | 351 / 516 ms | 63 |
| 0 | 80 ms | 1,280 ms | 607 / 3,834 ms | 361 / 664 ms | 123 |
| 3 | 320 ms | 1,280 ms | 311 / 1,430 ms | 329 / 410 ms | 31 |

All six ASR runs returned one final, 22 positive word spans inside the clip, no speaker tags and a single `en-US` language code. Context 1 also opened a second `pt-BR` stream on the same recognizer and closed it after one push without requesting a final. This checks cancellation before the first read. It leaves Portuguese speech, cancellation during computation and automatic language selection untested.

Standalone V3 streaming produced 1,101 frames on a 10 ms grid and three segments on each backend, with eight available slots. Drain took 669 ms on CPU and 189 ms on CUDA. A segment count says nothing about the number of distinct people. Slots expire with each process.

The ASR diagnostic named `CPU` or `CUDA0`. Standalone diarization exposes no equivalent backend field in this SDK. The CPU workers loaded ggml-cpu. CUDA workers loaded both ggml-cpu and ggml-cuda. All four CUDA processes recorded nonzero GPU Engine running time on the 3D engine. The launcher requires this process-level evidence on a 3D or Compute engine. It cannot identify placement of individual operators.

The test also rejected an absent CPU archive offline and an altered archive of the correct size. The bilingual corpus, matched endpoints, word-to-speaker alignment, overlapping speech and long-session rotation remain open [qualification gates](../../docs/plan/qualification.md#proposed-pass-criteria).
