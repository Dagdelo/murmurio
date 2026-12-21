# What exists today

Evidence checked on 21 December 2026. These observations come from earlier builds and describe the starting point for the Windows implementation.

## Reproducible baseline

| Source | Verified state | Use |
|---|---|---|
| MurmurIO | The original Windows capture and file transcription diagnostics preceded the service. | Retain the probes as independent checks on source selection and decoding. |
| Tet-a-tet | Remote main and tag `v1.5.4` both resolve to `6927e45b2390cb86af6cc627137ae1019989763f`. Windows build `2026.1220.134532`. Sidecar Git tree `40ac527e7731599e5119eac1261d8d221b95803b`. | Stable reference for the first parity test. |
| Published source | The local copy of the [matching source archive](https://pkgs.tetatet.app.br/source/v1.5.4/tetatet-source-v1.5.4.tar.gz) has SHA-256 `a61fa5a1cb69e43ffb7369e6b0d6d5e92b2317102875f7e6de7c2a2bd70bd488`, matching the release inventory. | I compared all 92 Git blobs in the native sidecar, desktop speech engine, main-process speech directory and `TranscriptStore.ts`. All matched, including the 20 native files. This resolves the early brief's concern about missing public source for this release. |

The reference PC runs Windows 11 Pro build 26200 on an i9-14900K with 32 logical processors, about 128 GiB RAM and an RTX 4090 with 24 GB VRAM, driver 616.56. C and D are NTFS. Check free space again at install.

## What MurmurIO can reuse

| Original code | Current behavior | Work still needed |
|---|---|---|
| [Entry points](../../crates/engine/src/main.rs) lines 12–35, 44–137, 149 onwards | `capture-test` discovers sources once and optionally writes WAV. `transcribe` decodes a file, optionally on CPU. | Keep both diagnostics. Add unattended lifecycle, live input and persistence separately. |
| [Session discovery](../../crates/engine/src/sessions.rs) lines 19–136 and [capture](../../crates/engine/src/capture.rs) lines 59–139 | COM per thread, default mic and process-tree loopback through WASAPI 0.28.0, 16 kHz mono float, 100 ms shared buffer. Flags timestamp errors, discontinuities, waits and gaps over 5 ms. Uses creation times to avoid false PID ancestry. | Watch devices and session births, handle shared sessions, enforce selection before capture, retain packet timing through the sink and isolate slow consumers. Current sink receives only sample slices. |
| [Decoder](../../crates/engine/src/decode.rs) lines 13–85 and [words](../../crates/engine/src/words.rs) lines 21–55 | `whisper-rs` 0.16.0, `whisper-rs-sys` 0.15.0, bundled whisper.cpp 1.8.3. Greedy, flash attention, CUDA log check at state creation. Rejects fewer than 1,800 samples. Joins UTF-8 bytes, excludes punctuation from confidence and discards words over 64 characters. | The release uses a different decoder, CPU context policy, timing units and word rule. Retain the regression fixtures. Keep the old fixed-language allocation and multisegment timestamp risks out of the service. |
| [Windows build](../../scripts/win-cargo.sh) and [toolchain setup](../../scripts/win-cargo.cmd) | WSL copies to a disposable Windows mirror with `rsync --delete`, excluding WAVs, build output and Git. Visual Studio 2022, Ninja, portable CUDA and libclang. `build.rs` contains a CUDA-specific CRT workaround. | Provision a MurmurIO toolchain and immutable install independently. Keep every database, recording and model store outside the mirror. Scope the old link workaround to its existing target. |

The two local unquantized-size files are 1,624,555,275 and 487,601,967 bytes. Their SHA-256 prefixes are `1fc70f774d38` and `1be3a9b20638`. Neither matches a release quantization. The installed Rust binding's `whisper_params.rs:289–293` transfers an allocated language string with `into_raw`. The previous review flagged a leak. Measure lifetime allocation before considering this binding for repeated service use.

## What prior runs establish

| Experiment | Result | Limits on comparison |
|---|---|---|
| MurmurIO capture, 18–19 December | Mic plus seven apps for 10 s at 99.8–100% wall-clock coverage. Later mic plus eight apps for 5 s at least 99.7%, longest wait 24 ms, no timestamp gaps. | Startup discovery and short steady capture only. Coverage alone misses duplicated or misattributed samples. |
| MurmurIO English JFK, warm decode of 3 s / 11 s | Turbo CUDA 43 / 89 ms, Small CUDA 42 / 122 ms, Small CPU four threads about 5.5 / 6.7 s. First GPU decode 130–224 ms. | Median after warm-up, 20 GPU or five CPU runs. File decode excludes endpointing and queueing. |
| Tet-a-tet CUDA phase 1b, same clip lengths | Turbo q5_0 CUDA 46 / 110 ms, Vulkan 51 / 99 ms. Small q5_1 CUDA 45 / 149 ms, Vulkan 50 / 130 ms, CPU 545 / 1,429 ms. | Medians of five with flash attention, shared GPU. These results justify measuring the release CPU path separately. |
| Speech lab `m1`, pt-BR, 25 FLEURS dev clips through Opus | Vulkan Turbo first-word p50/p95 465/638 ms, with NVENC 409/550 ms. Both runs had 29 errors in 565 reference words, 5.13% WER. Small with NVENC 11.2%. The no-load Small run had a 30 s gap and 18.9% WER. | I checked both Turbo summaries among 61 local summaries in 62 run directories. Replaying the same clips adds no independent speech. First-word time starts at a word boundary. |
| Lab language and resource tests | Small en-US auto vs fixed WER 16.0% vs 15.7%. Stable-word p50 1,462 vs 732 ms. Three-model configurations ran on the GPU, whole-card peak across the matrix about 7.1 GB. Small plus Medium on four CPU cores stopped. | Single input. These tests don't establish sustained multi-app performance. |
| v1.5.4 English playback | 52:33, 817 finals, 7,172 words, 1,858 ms startup. Speech onset to first text 473/605 ms p50/p95. Speech end to final 472/621 ms. Final queue 0/5 ms, decode 100/240 ms. No capture gaps or engine restarts, one rejected result. | CUDA Turbo q5_0, 12 threads, 350 ms previews, 300 ms silence, greedy. Local playback on candidate `5d2f10d8d`, release changes confined to version and changelog per verification report. No reference WER or simultaneous microphone result. |

The 52-minute JSON also reports a different `finalLatencyMs` p95 of 546.86 ms. It estimates delay from enqueue plus configured silence. Use `finalAfterSpeechMs` for the 621 ms comparison. The older admin page retains at most 2,048 samples per account/hour and has a duplicate-window Refresh bug. The local patch passed its tests separately. Use full event data for qualification.

## Failure evidence and design changes

- The 17 December caption stop has no proven cause. The lab reproduced malformed results waiting for a 30 s timeout, an idle freeze, a terminal overload refusal and short repeated phrases. Exclude `f1` fault gaps because their clocks were wrong. In `f2–f4`, a second GPU model reduced the freeze gap to about 4.4–4.7 s. A warm CPU spare recovered crashes in 0.65–0.84 s and freezes in 7.3–7.5 s after fixes. Reset counters on role change and wait for a usable result before handing back.
- v1.5.4 handles reversed ends, malformed replies, repetition and idle pings. Simulated loss of all responses recovered in 8.23 s on CUDA, 6.28 s on Vulkan and 5.34 s on CPU. A live control loop with a stuck decoder still needs a separate progress deadline. See `SttHostProcess.ts:453–480, 875–904`.
- The original [revision 5](../design.md) proposed a logon task, WSL portal, hourly private files, a warm Small spare, a Large quality pass and eventual integration into Tet-a-tet. Earlier design reviews raised persistence and failure issues. The 19 December code review passed after seven fixes and eight reported tests. Its scope covered capture, decoding and related sections. It didn't qualify the full service design.
- The original proposal for a common lab line format predates several changes. Lab `DESIGN.md:221–253` describes wall and monotonic clocks, generation, sequence per file and paired fault events. Older runs can lack generation or stream-open events. Retain raw evidence separately. Match on run, file and sequence, ignore incomplete trailing lines, mark missing dimensions unknown and allowlist numeric fields for offline comparisons. Never ingest a lab's private directory into the dashboard.
- The new brief gives each project its own lifecycle. Reuse the sidecar source and portable regression cases. The per-app source set, durable record, dashboard login and copy cursor belong to MurmurIO. Tet-a-tet keeps its peer consent, networking, recording policy, installation and release decisions.

## Reproduce the research

1. Check the [pinned upstream source](../../reference/whisper/README.md) and [native build](../../native/whisper/README.md).
2. Run the [bilingual replay](../../reference/replay/README.md) and the [Nemotron experiment](../../reference/nemotron/README.md) with public inputs.
3. See the [qualification plan](qualification.md) for coverage, timing and data retention requirements. Keep test recordings and reports outside the repository.
