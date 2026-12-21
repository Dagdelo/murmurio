# MurmurIO Whisper worker

This Windows x64 process accepts framed PCM on stdin and replies on stdout. It normally opens one Whisper model and one Silero context per slot. The host owns capture, source permissions, model verification and deadlines. See the [source record and local changes](../../reference/whisper/README.md).

`murmurio-stt --vad-only <silero-model>` uses the same speech detector for the [Nemotron test](../../reference/nemotron/README.md). This mode requires a CPU LOAD, reports an empty ASR model digest and rejects decode requests. The ordinary Whisper mode still accepts an initial prompt. An enabled glossary reserves up to 200 UTF-8 bytes for complete terms and separators per language. Preview requests use the remaining space for trailing context. A disabled glossary preserves the original prompts and empty final prompt.

## Build and replay

Run from the repository root in WSL. The scripts use D:\murmurio-build\native, outside the Windows Cargo mirror. Install VS 2022 Build Tools with C++ and Ninja, CMake 4.2.3, and the model files listed in [models.sha256](../../reference/whisper/models.sha256) under D:\murmurio-build\models. The CPU check uses Small and Silero. The GPU check uses Turbo and Silero. Set CUDA_PATH and VULKAN_SDK to the toolkit and SDK roots in D:\murmurio-build\env.cmd or the environment of cmd.exe. The GPU build requires both SDKs. It links cudart statically and copies the operator's two cuBLAS DLLs locally.

```sh
scripts/whisper.sh v1-cpu
scripts/whisper.sh cpu
d=/mnt/d/murmurio-build/native
python3 scripts/whisper-replay.py "$d/oracle-cpu/bin/tetatet-stt.exe" "$d/v2-cpu/dist/murmurio-stt.exe" cpu

scripts/whisper.sh v1
scripts/whisper.sh v2
python3 scripts/whisper-replay.py "$d/oracle/bin/tetatet-stt.exe" "$d/build/dist/murmurio-stt.exe" cuda
```

The first build needs the pinned whisper.cpp download. Only the two v1 commands need the public Tet-a-tet archive. Each command runs CTest with the pinned JFK WAV, including real decode and cancellation. The Python 3.11+ replay compares VAD and result bytes after the same silent warm-up. It prints both no-speech scores. Pass `--exact` to require equality there too, which exposes the intentional v2 fix. Timings include pipe transport. The v2 load also includes model hashes and a silent decode.

The v2 `dist` directory contains the local runtime and an unsigned `murmurio-stt.sha256`. Use a verified copy of that inventory outside the writable build as the host's trust anchor. Don't distribute the local CUDA build. Remove neither drivers nor SDK files to exercise Vulkan. Use a separate staging directory with only the executable and base DLLs, excluding ggml-cuda and cuBLAS.

## Protocol v2

Each frame starts with a little-endian u32 byte count including its u8 type. The count must be 1 through 1,048,576. All integers are unsigned little-endian unless stated otherwise. Strings use UTF-8 with a byte count prefixed as u8 or u16. PCM is signed little-endian i16 mono at 16 kHz through the end of the frame.

One worker generation binds the two pipes at LOAD. A stream S contains slot u8 and generation u64. A decode identity D contains S, request u64, utterance u64, window base u64, final u8, and language str8. Generation and request IDs are nonzero and increase per slot and per worker respectively. Language is `pt` or `en`. Types below are hexadecimal.

| Host | Reply |
|---|---|
| 01 LOAD, version u8 = 2, worker u64, threads u8, language str8, device u8, beam u8 | 81 READY, version u8, worker u64, slots u8 = 9, flags u32, then str8 fields for version, Whisper commit, adapter, model SHA-256, Silero SHA-256 and executable SHA-256 |
| 07 OPEN, S, absolute start u64 | 87 OPENED, S |
| 02 VAD, S, sequence u64, absolute start u64, EOF u8, PCM | 82 VAD_RESULT, S, sequence u64, processed end u64, count u16, pairs of absolute start and exclusive end u64 |
| 03 DECODE, D, prompt str16, PCM | 83 RESULT, D, no-speech f32, text str16, word count u16, then text str16, start and end u32 in window-relative ms, confidence f32 per word |
| 04 RESET, S | 88 RESET_ACK, S |
| 05 CANCEL, request u64 | 84 CANCELLED, D, if the job is still pending |
| 06 PING | 86 PONG |
| Any invalid request or failed operation | 85 ERROR, code str8, request u64 or zero |

LOAD accepts 1 to 64 threads, beam 1, 3 or 5, and devices 0 auto, 1 CPU, 2 GPU or 3 strict CUDA. READY flags are 1 for CPU, 13 for CUDA and 21 for Vulkan. The worker checks the encoder's first matrix multiply during a silent warm-up. Strict CUDA fails if that check disagrees with the probe.

Start VAD at sequence zero. A gap or repeat requires RESET and OPEN. EOF can carry zero samples. Only EOF pads a partial window, and replies exclude the padding. RESET clears carry and cancels queued work for the slot. A running cancellation can arrive after RESET_ACK with the old generation. Drop stale identities before updating credits. The queue holds 18 waiting decodes. A request may carry up to 30 seconds of audio and 200 UTF-16 units of prompt. Use the protocol limits in [the engine plan](../../docs/plan/engine.md) for results.
