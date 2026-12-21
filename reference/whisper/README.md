# Native source record

I extracted the 20 files under `tetatet-source-v1.5.4/fluxer_desktop/native/tetatet-stt-sidecar/` from the [published v1.5.4 archive](https://pkgs.tetatet.app.br/source/v1.5.4/tetatet-source-v1.5.4.tar.gz). The [file list and original hashes](upstream.sha256) cover all files, including the tests. All have Git mode 100644.

| Item | Pin |
|---|---|
| Release commit | `6927e45b2390cb86af6cc627137ae1019989763f` |
| Archive SHA-256 | `a61fa5a1cb69e43ffb7369e6b0d6d5e92b2317102875f7e6de7c2a2bd70bd488` |
| Reconstructed native Git tree | `40ac527e7731599e5119eac1261d8d221b95803b` |
| whisper.cpp v1.9.5 and ggml | [commit and archive digest](../../native/whisper/WHISPER_COMMIT) |
| JFK WAV from that archive | `59dfb9a4acb36fe2a2affc14bacbee2920ff435cb13cc314a08c13f66ba7860e` |
| Weights | [Local checks](models.sha256) and [upstream revisions](../../docs/plan/engine.md) |
| Windows SDK tools | MSVC 19.44.35223 x64, Ninja 1.12.1, CMake 4.2.3 Release, CUDA 13.1.1, nvcc 13.1.115, cuBLAS 13.2.1.1 and Vulkan SDK 1.4.370.0 |
| CUDA targets | PTX 75, 80, 90 and machine code 86, 89, 120a, 121a |
| CUDA imports | [cuBLAS and cuBLASLt](runtime.sha256) from the local toolkit, static cudart |

## MurmurIO changes on 21 December 2026

Use the [build and replay commands](../../native/whisper/README.md) to reconstruct the oracle. Compare the pristine source with `diff -ru /mnt/d/murmurio-build/native/v1 native/whisper`.

- CMake builds murmurio-stt. The Windows stage target copies only configured runtime artifacts. It excludes tests and parakeet.
- The generated whisper.cpp retains the scheduler cancellation patch and its SHA-256 guard. A local probe records the actual device assigned to an encoder matrix multiply. The v2 worker compares that device with the requested backend after successful warm-up.
- The pinned prompt decoder requests only its final logits row at whisper.cpp line 528. Line 3014 skips all other rows. Lines 7353 and 7354 read row zero for no-speech, which can still contain the preceding decode. The generated v2 source fetches and scores the current start-of-transcript row. The pristine v1 oracle retains the original behavior.
- When a CPU window changes length, flash attention can read stale padding. The encoder writes n_ctx values at lines 2184 and 2185, while attention reads n_ctx_pad. Cross attention uses a padded layer stride at lines 2365 to 2369. V2 clears the two affected buffers when the context size changes. The integration test repeats JFK after silence and after a three-second window on a different slot.
- Protocol v2 adds the worker and request identities, nine slots, 64-bit sample positions, strict sequence checks, EOF clipping, reset acknowledgment, per-request language, bounded queues and digest reporting. Windows uses CNG and limits backend discovery to the executable directory. Linux tests use OpenSSL.

## Notices

Tet-a-tet sidecar sources and adaptations retain AGPL-3.0-or-later. See the repository [license](../../LICENSE). MIT notices cover [whisper.cpp and its bundled ggml](LICENSE.whisper.cpp), [Whisper weights](LICENSE.whisper) and [Silero](LICENSE.silero). CUDA components remain subject to the operator's NVIDIA license. No weights, SDK files or built binaries belong in the source tree.

## Local smoke results

I ran CTest on Windows 11 with the public JFK sample. The CPU builds passed 868 checks for v1 and 1,283 for v2. CUDA passed 870 and 1,285 respectively. I also replayed the sample against separate Vulkan-only folders. The 17 files in the combined v2 stage passed their checksum checks. The dumpbin dependency report showed no dynamic cudart or Visual C++ redistributable imports.

These single observations on the RTX 4090 with driver 616.56 use 12 threads, fixed English and greedy decoding. They measure the two processes over WSL pipes. V2 startup includes silent warm-up and hashing. V1 runs the same silent decode after READY. The comparator checks the digests after measurement.

| Device and model | v1 / v2 launch to READY | v1 / v2 decode | Matching VAD spans | Matching result bytes |
|---|---|---|---|---|
| CPU Small q5_1 | 219 / 505 ms | 566 / 579 ms | 78 | 505 |
| CUDA Turbo q5_0 | 637 / 1,188 ms | 72 / 72 ms | 78 | 507 |
| Vulkan Turbo q5_0 | 711 / 1,127 ms | 70 / 71 ms | 78 | 507 |

The first v2 Vulkan startup took 8,103 ms. Repeat timings alone miss this cost. The matched bytes cover text, all words, times and confidences. They exclude the corrected four-byte no-speech value. On CPU that value changed from 0.000012483873 to 0.069684565. The unmodified scoring path failed two interleaving assertions. After correcting it, changing the preceding window length still changed the transcript. Clearing stale attention padding fixed that second failure. The source archive and the v1 oracle remain unchanged. A single public clip does not establish bilingual quality or latency under concurrent capture.
