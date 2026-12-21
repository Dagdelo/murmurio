# MurmurIO

MurmurIO transcribes a microphone and selected Windows application trees locally in Portuguese or English. The Windows service owns policy, records and a loopback HTTPS dashboard. An interactive tray agent supervises capture and the native Whisper worker. Each installation has its own models and data. The browser can close while the engine runs.

**Development build.** The code and offline workflows are available for testing. Installed-account, reboot and 24/96-hour checks are still pending. This repository contains source and synthetic tests. Keep recordings, databases, certificates and downloaded weights outside the checkout.

## Reproduce the Windows build

Use Windows 11 x64 with AVX2, Rust MSVC and WSL Rust 1.98.1, VS 2022 Build Tools, Ninja, CMake and libclang. Use a writable `D:\murmurio-build` outside the repository. The Windows Cargo helper syncs sources to `D:\murmurio-build\repo`. That mirror is disposable.

1. Place the three [pinned model files](reference/whisper/models.sha256) in `D:\murmurio-build\models`. The [model inventory](docs/plan/engine.md#weights-verified-against-repository-metadata) links to each upstream revision. Use the original filenames.
2. Supply `CUDA_PATH`, `VULKAN_SDK` and `LIBCLANG_PATH` in the Windows build environment or local `D:\murmurio-build\env.cmd`. See the [native build](native/whisper/README.md) and [toolchain pins](reference/whisper/README.md). The Rust service build uses the separate CUDA worker. The original Rust WAV diagnostic keeps its own build feature.
3. In WSL run the following from the repository root.

```sh
cargo test --workspace --locked
scripts/whisper.sh v2
scripts/win-cargo.sh build --release --locked --workspace --no-default-features --features murmurio-engine/service
```

For a CPU-only test worker, use `scripts/whisper.sh cpu` and pass `-NativeRoot D:\murmurio-build\native\v2-cpu\dist` to [package.ps1](scripts/package.ps1). Select Small and CPU for replay. Building the reference sidecar and regenerating the TypeScript fixture are optional. Normal tests consume the checked-in vectors.

## Workstation checks

In PowerShell 7.4 or newer, make `playwright-core` available to Node through `NODE_PATH`. Use a fresh package directory, installed Chrome and an absolute Edge executable path. The [local workflow](scripts/check-workstation.ps1) runs Clippy, Rust tests, a synthetic week of metrics, isolated certificate and installer policy tests, both browser suites, package verification and dual-stream CUDA replay of the public JFK clip. It leaves the Windows service and trust stores alone.

```powershell
Set-Location D:\murmurio-build\repo
.\scripts\check-workstation.ps1 -PackageRoot D:\murmurio-build\kits\local-check -EdgePath 'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'
```

For a file-only check with a verified kit, run the following in PowerShell. The command prints private preview and final text to its own console. Use `--pt` for Portuguese or `--cpu --small` for the CPU profile. Input must be 16 kHz mono PCM16. The two replay slots receive the same samples.

```powershell
$kit = 'D:\murmurio-build\kits\local-check'
& "$kit\murmurio-engine.exe" replay $kit 'D:\murmurio-build\native\build\_deps\whisper-src\samples\jfk.wav' --dual
```

The [bilingual replay](reference/replay/README.md) and [Nemotron lab](reference/nemotron/README.md) run offline against approved files. The service uses Whisper. NeMo streaming and speaker separation remain experimental.

## Installed behavior

The installer requires a signed kit, an independently trusted manifest digest, the owner's SID, administrator rights and explicit approval for the local HTTPS leaf. Development kits support replay and verification only. The [installer](scripts/windows-install.ps1) checks the recording volume before registering anything. The default is `D:\MurmurIO`. On a workstation with an untrusted D root, select `-RecordDrive C` for the protected `C:\ProgramData\MurmurIO\records` directory. That choice puts the store and deletion ledger on the same volume.

Open the dashboard from the tray, pair using the one-time code, select sources and confirm Start. Capture begins paused. Audio clips and Chrome title hints are off initially. Selecting an app includes its descendants. Chrome tabs share a process. A title is a best-effort observation, never a way to isolate a tab. Locking revokes browser access. A user switch, logout or loss of the capture lease ends input. Use the tray to stop independently of the browser.

Live shows tentative and committed text. Copy new advances only after all parts reach the clipboard. History searches retained finals, displays uncalibrated word scores and supports deleting records. Playback requires paused capture. PCM16 WAV clips follow the selected storage window and free-space limits. The [dashboard design](docs/plan/dashboard.md), [reviewed plan](docs/plan/README.md) and [qualification criteria](docs/plan/qualification.md) describe the remaining release work.
