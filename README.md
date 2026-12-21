# MurmurIO

MurmurIO transcribes a microphone and selected Windows application trees locally in Portuguese or English. The Windows service owns policy, records and a loopback HTTPS dashboard. An interactive tray agent supervises capture and the native Whisper worker. Each installation has its own models and data. The browser can close while the engine runs.

**Development build.** The foreground app supports live testing. Installed-account, reboot and 24/96-hour checks are still pending. This repository contains source and synthetic tests. Keep recordings, databases, certificates and downloaded weights outside the checkout.

## Use MurmurIO Test

1. Double-click **MurmurIO Test** on the Windows desktop. It opens a terminal and a separate Chrome window. The test starts paused and has no tray icon.
2. Press **Enter** in the terminal. Enter the latest 10-digit code in Chrome within 60 seconds.
3. Under **Settings**, choose a microphone or a playing app and its language. Choose **Review changes** and **Save settings**, then **Start capture** and confirm.
4. To stop recording, choose **Pause capture** or type **P** and press **Enter** in the terminal. **Pause updates** only freezes the Live view.
5. To quit, type **Q** and press **Enter**. Closing the dedicated dashboard or locking Windows also ends the test. The next launch starts paused.

The test stores history and preferences under `%LOCALAPPDATA%\MurmurIO Test\history`. It runs in the signed-in session, uses a temporary local HTTPS certificate and leaves the Windows certificate stores and service registry alone.

## Choose an engine and add names

Start with **Whisper Large v3 Turbo** on CUDA. It produced earlier first text and fewer word errors in the [50-clip comparison](reference/replay/README.md#workstation-results). To try the optional engine, pause capture and choose **Settings → Transcription → Model → Nemotron 3.5 Streaming 0.6B (Q8)**. Save the change and start capture again. Use the same steps to switch back. The foreground test offers Nemotron when its [local kit](reference/nemotron/README.md#local-streaming-kit) passes verification. The installed service build keeps Whisper.

While paused, open **Settings → Glossary**. Add one name or technical phrase per line under English or Portuguese, enable **Use glossary** and choose **Save glossary**. A source uses its selected language. The glossary gives the model hints and can introduce false matches. It leaves earlier transcripts unchanged.

- Put the most important terms first. Whisper takes complete phrases up to a 200-byte prompt budget. The editor shows how many fit. Nemotron accepts the whole saved list for the selected language.
- Each list accepts 100 distinct phrases and up to 8,192 UTF-8 bytes in total. Each phrase can contain up to 80 characters and 200 UTF-8 bytes. Blank lines and duplicates are ignored.
- The glossary starts off. Saving writes the lists to the local policy file under the account's access controls. Turning the glossary off preserves them. Clear the lists, turn the switch off and save to remove them. Status and metrics omit the phrases.

## Copy transcripts

Click a finished row in **Live** or **History** to copy it. **Ctrl + click** toggles a row. **Shift + click** selects a range from the last anchor. **Ctrl + Shift + click** adds a range. Use **Ctrl + C** to copy the selected rows or drag to select words. Checkboxes select without copying. The **Open** button in History still opens the passage. Copying individual rows leaves **Copy new** unchanged.

Open **Copy format** from Live, History or Settings while recording or paused. Choose a source, enter a name under **Copy as** and choose **Save format**. Clear the name to restore the original. Aliases follow each source across sessions and only affect copied text.

The default timestamp includes the date, time and UTC offset. Choose **Compact** for `14:06`, **Hidden** to omit the timestamp or **Custom** for a pattern such as `[HH:mm:ss]`. Supported tokens are `YYYY`, `YY`, `MM`, `DD`, `HH`, `mm`, `ss` and `Z`. For example, an alias of `Interview` and a custom timestamp produce `[14:06:31] · Interview · Good morning.`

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

### Prepare the desktop shortcut on a fresh workstation

Build the interactive app separately in WSL so the service packaging directory only contains the service build.

```sh
scripts/win-cargo.sh build --locked --release -p murmurio-service --features local --target-dir target/local
```

Use Chrome and PowerShell 7.4 or later in their standard Windows installation folders. In PowerShell, supply a development kit and its trusted manifest digest from the package build. The [preparation script](scripts/prepare-local-test.ps1) checks the kit and creates a private test directory and desktop shortcut. It refuses to overwrite either.

```powershell
Set-Location D:\murmurio-build\repo
.\scripts\prepare-local-test.ps1 -PackageRoot $kit.PackageRoot -ExpectedSha256 $kit.ManifestSha256
```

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

The [bilingual replay](reference/replay/README.md) and [Nemotron lab](reference/nemotron/README.md) run offline against approved files. Speaker separation remains a separate lab experiment.

## Installed behavior

The installer requires a signed kit, an independently trusted manifest digest, the owner's SID, administrator rights and explicit approval for the local HTTPS leaf. Development kits support replay and verification only. The [installer](scripts/windows-install.ps1) checks the recording volume before registering anything. The default is `D:\MurmurIO`. On a workstation with an untrusted D root, select `-RecordDrive C` for the protected `C:\ProgramData\MurmurIO\records` directory. That choice puts the store and deletion ledger on the same volume.

Open the dashboard from the tray, pair using the one-time code, select sources and confirm Start. Capture begins paused. Audio clips and Chrome title hints are off initially. Selecting an app includes its descendants. Chrome tabs share a process. A title is a best-effort observation, never a way to isolate a tab. Locking revokes browser access. A user switch, logout or loss of the capture lease ends input. Use the tray to stop independently of the browser.

Live shows tentative and committed text. Copy new advances only after all parts reach the clipboard. History searches retained finals, displays uncalibrated word scores and supports deleting records. Playback requires paused capture. PCM16 WAV clips follow the selected storage window and free-space limits. The [dashboard design](docs/plan/dashboard.md), [reviewed plan](docs/plan/README.md) and [qualification criteria](docs/plan/qualification.md) describe the remaining release work.
