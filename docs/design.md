# MurmurIO: design

See the [Windows service proposal](plan/README.md) for the current review. This revision preserves the earlier design and measurements.

Status: proposed, revision 5, 2026-12-18. Author: Claude Opus 5.5 (Anthropic, top tier). MurmurIO builds its own transcription
engine and every other piece in Rust; Tet-a-tet will later replace its transcription layer with MurmurIO. Revision 5
folds in the reviews of revision 4 (Astra and Neon FAIL, Fable's independent plan), the lab's measurements, and step 1
of the build: capture now works on this PC (section 3). Defaults the owner hasn't confirmed yet are marked
*provisional*.

Earlier speech experiments informed the roles, presets, recovery strategies, latency targets and event format in this historical proposal.

## 1. What it is

MurmurIO listens 24/7 to the owner's microphone and to what his PC plays. It transcribes in real time in pt-BR and
en-US, keeps the source of every word (his mic, each app, each Chrome tab where it can tell), stores text, audio and
metrics with retention, and off-loads them to R2. A web portal shows the engine's state, live captions, metrics and
records.

```
Windows 11, owner's session                              WSL2, systemd user units
  murmurio-engine.exe (logon task)                         murmurio-portal (Linux binary)
   ├─ capture: mic, per-process loopback, session watch      ├─ ingest: engine files from /mnt/d (crash-safe)
   ├─ Chrome tab attribution (UI Automation)                 ├─ store: SQLite on WSL disk, audio on /mnt/d
   ├─ streams: ring, VAD, utterances, LocalAgreement         ├─ HTTP murmurio.localhost:47321, SSE
   ├─ router: roles, failover, governor                      └─ housekeeper: retention, R2 off-load
   ├─ writes D:\MurmurIO\engine\runs\..., spool\*.wav       murmurio-health.timer: portal health, engine heartbeat
   └─ workers: murmurio-engine.exe worker × N (one model each, job object)
```

## 2. Language and libraries

Rust for the engine, workers and portal: one workspace, two binaries (the engine, which also runs as a worker, and the portal). The portal's browser side is HTML, CSS and a
little JavaScript, because that's what browsers run.

| Need | Crate or tool | Why, and what was checked |
|---|---|---|
| Windows APIs (WASAPI, sessions, UI Automation, DXGI) | `windows` 0.62 | Microsoft's own bindings, MIT or Apache. The probe builds and runs with it here |
| Speech recognition | `whisper-rs` 0.16 (whisper.cpp) | Unlicense. Built with the `cuda` feature (owner decision, 2026-12-19). Wraps whisper.cpp's Silero VAD |
| VAD for streaming | Open, decided in step 2 | whisper-rs-sys 0.15's whisper.cpp lacks the streaming `no_reset` VAD call. Options: a newer pinned whisper.cpp, or a small pure-Rust VAD. I'll measure both on recorded audio |
| WAV spool | `hound` | Small, pure Rust |
| Portal HTTP and SSE | `axum` on `tokio` | The usual Rust stack for HTTP with streaming responses |
| Storage | `rusqlite` with `bundled` (FTS5) | SQLite compiled in, so the same version everywhere |
| Charts | uPlot, vendored (MIT, one file) | Both reviewers judged hand-made SVG charts too costly |
| Audio to Opus, off-load | `ffmpeg`, `rclone` (current release, installed to `~/.local/bin`) | Already proven tools; WSL's rclone 1.60 is from 2022 |

**Builds.** Windows binaries are built with the installed Windows Rust 1.98.1 (MSVC, Visual Studio Build Tools, CMake),
from a mirror of the repo on `D:\murmurio-build` (cargo doesn't work from a `\\wsl.localhost` path). The portal is built
in WSL. whisper.cpp runs on CUDA, so the GPU build needs an NVIDIA card (this PC has an RTX 4090) and the CUDA toolkit on
Windows. `scripts/win-cargo.sh` builds with Visual Studio 2022, Ninja and a portable CUDA 13.1.1 (not a system install).
`D:\murmurio-build\env.cmd`, local to this PC, sets `CUDA_PATH` and `LIBCLANG_PATH`. `--no-default-features` builds
without CUDA. At run time the CUDA build needs `cublas64_13.dll` and `cublasLt64_13.dll`; step 8 copies them next to
the engine.

## 3. Capture (built and measured on this PC, 2026-12-18)

`murmurio-engine capture-test` (step 1, committed) captures the mic and every audio-session owner at once and prints
per-stream stats. Measured over 10 s: the mic and 7 app streams (Chrome, Slack, Steam, VS Code, Windows Terminal, two
WSL `msrdc`) ran concurrently at 16 kHz mono. Coverage was 99.8 to 100% of wall-clock time; the longest wait between
packets was 24 ms; there were no timestamp gaps, timestamp errors or timeouts. Chrome's real audio came through.

**Built so far:** one-shot discovery at start, mic plus every session's tree root, and the stats. **Planned (step 3):**
new sessions while running, device changes, Chrome audio-service restarts, and re-checking a process's start time just
before capturing it, so a pid reused since discovery can't capture the wrong app.

- **Mic:** WASAPI shared capture of the default input, 16 kHz mono float via `AUTOCONVERTPCM` (the `wasapi` crate,
  MIT, wraps it).
- **Per app:** process loopback with `INCLUDE_TARGET_PROCESS_TREE` on every process that owns an audio session. A
  session owner whose ancestor also owns one is skipped, because the ancestor's tree already includes it. A parent
  counts only if it started strictly before the child (process start times), so a recycled pid can't hide an
  unrelated app; when unsure, both are captured (tested). Limits: tree capture mixes descendants, so a denied child
  inside an allowed parent can't be removed; and a session shared across processes reports the pid that created it.
- **No clipped onsets.** Loopback keeps delivering silent packets while an app is quiet (measured: 1,000 packets in
  10 s per idle app), so streams stay open for as long as the app's session exists instead of opening when sound
  starts. VAD decides what gets decoded; an open idle stream costs almost nothing.
- **Gaps** are measured from packet timestamps (the device position counts device-rate frames, not converted ones). A
  gap next to a packet whose timestamp Windows flags as bad isn't measured; those packets are counted instead.
- **Chrome:** all tabs play through one `audio.mojom.AudioService` process (one session for 57 processes), so tabs in
  one Chrome instance can't be split from outside. Per-tab **attribution** comes from UI Automation: each tab's
  accessible name carries an "Audio playing" marker. The engine polls the tab strips every 500 ms, only while Chrome's
  stream has sound, and labels each Chrome segment with the playing tab's **title** (*provisional*: stored privately
  with the transcript, never in metrics or logs). Ambiguous when several tabs play. Still to measure in step 5: the
  marker text in Chrome's pt-BR UI, and the polling cost (UI Automation turns on Chrome's accessibility tree).
- **Real per-tab separation, later:** a site in its own Chrome instance (`--user-data-dir`) gets its own audio
  process and so its own stream; or an extension with `tabCapture` (needs a click or shortcut per tab).
- **What gets transcribed** (*provisional*): every app except a deny list, seeded with music players and games.
  Denied apps aren't decoded or stored.
- **Mic bleed:** without headphones, speaker audio also reaches the mic and would be transcribed twice. Step 5 marks
  mic segments that overlap an app segment with near-identical words as `bleed` and hides them by default.
- **Devices change:** on `AUDCLNT_E_DEVICE_INVALIDATED` or a default-device change, the stream reopens; when Chrome's
  audio service restarts, its session reappears under a new pid and gets a new stream. Elevated apps can't be captured
  by a non-elevated engine; the overview lists them.
- **Caps:** 8 open app streams; decoding is limited by the instances (section 4), not by open streams.

## 4. Engine

- **Processes.** `murmurio-engine.exe` owns capture, rings, VAD, utterances, routing and output. Each model instance is
  `murmurio-engine.exe worker --model …` (same binary), holding one whisper.cpp context and doing **one decode at a
  time** (a context isn't safe for concurrent use). All workers sit in a Win32 job object with
  `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so if the engine dies, its workers die and free their VRAM.
- **Worker channel:** frames `u32 magic | u32 length | u8 type | payload` on the worker's stdin and stdout. whisper.cpp
  and ggml logs go through their log callbacks to stderr, so stray text can't corrupt frames; a bad magic kills the
  worker.
- **Audio** lives in the engine's ring (30 s per stream). A replacement worker re-decodes the utterance in progress.
  If a stream's backlog passes the ring, the oldest unprocessed audio is dropped and counted (`audio.gap`), never
  silently.
- **Model set for this PC** (*hard-coded*, from the lab's measurements on this machine, all on
  Vulkan; CUDA decode times are below):
  - L is large-v3-turbo on the GPU: first word p50 0.41 to 0.47 s, WER 5.1%.
  - Q is large-v3 on the GPU.
  - S is small on 4 CPU threads, warm.
  - The lab measured up to 3 models on the card at 7.1 GB peak VRAM, with no stalls.
  - Measured on CUDA (whisper.cpp 1.8.3, flash attention, RTX 4090, English clip, median of 20 decodes after the
    first): turbo takes 43 ms for 3 s of audio and 89 ms for 11 s; small takes 42 and 122 ms. The first decode after
    loading takes 130 to 224 ms, so a worker decodes once before it reports ready.
  - **Open problem:** small on 4 CPU threads (i9-14900K) takes 5.3 to 6.7 s for either clip, because whisper always
    encodes a 30 s window. That can't keep up with live speech. Step 3 has to try more threads, a shorter encoder
    window or a smaller model before S counts as a live fallback.
  - whisper.cpp falls back to the CPU without an error, so a GPU worker fails to load unless CUDA really started.
- **Language** (*provisional*): one multilingual set, with language detected per utterance and limited to pt and en.
- **Deferred to the Tet-a-tet step:** tiers T0 to T4, the governor and the benchmark.
- **GPU device** is picked from ggml's own device list (name and LUID), not by DXGI index. DXGI sees extra adapters
  here, and its index differs.
- **Streaming:**
  - VAD per stream; utterances of 0.2 to 15 s.
  - L emits an interim every 300 ms, using LocalAgreement-2 (Macháček et al., 2023) over at most 6 s.
  - L also writes the final; Q's quality revision then replaces it.
- **Word sanity** (from the lab): a word's end is clamped to be no earlier than its start, and a word over 64
  characters is dropped as a token loop. Step 3 logs both as content-free codes. Word times in clips long enough to give
  several segments may be refined against the wrong audio in whisper.cpp 1.8.3 (found in review, not yet tested).
- **Failover:**
  - A dead worker restarts with backoff 1, 2, 5, 10 and 30 s, and never gives up.
  - Q covers live decoding while L restarts; S is promoted when Q is also out.
  - **Liveness:** a worker with a decode in flight and no output for max(2 s, 4 × its p95 decode time) is killed. The
    lab's 4 s window set the floor of its freeze gap, so a shorter window is the lever.
  - **Silent-instance rule:** it's timed from the second final, and its count resets when an instance changes role.
    The lab saw a false positive without that.
- **VAD** (decided in step 2 by measurement): whisper-rs's batch Silero re-run over the open window (no new crate), or
  a small Rust VAD if that costs too much.
- **Output** (`D:\MurmurIO\engine\`):
  - `runs\<run>\events-<UTC hour>.jsonl`, `samples-<UTC hour>.jsonl` (content-free) and
    `transcript-<UTC hour>.jsonl` (private).
  - `spool\<run>-<stream>-<utt>.wav`, written as `.tmp` and then renamed.
  - A heartbeat file every 5 s.
  - The engine checks free space before every spool write, and stops spooling audio under 15 GB free on D:.
  - The portal owns these files once it has ingested them (section 6).
- **Tet-a-tet later:** a versioned named-pipe API with a token, starting from the lab's protocol v1. Tet-a-tet's
  pushed PCM becomes one more source.

## 5. Running 24/7

- **Engine:** the `MurmurIO engine` task starts at the owner's logon, in his session. Capture and UI Automation need
  that session, so a session-0 service won't work.
  - `ExecutionTimeLimit` is `PT0S` (the default is 72 h), and only one instance may run.
  - The process is hidden, with no console window.
  - An in-engine watchdog thread exits the process if the main loop stops ticking for 10 s.
  - Its workers die with it, through the job object.
- **Watch, from Windows** (not through WSL interop, which systemd units here can't reach): the `MurmurIO engine watch`
  task runs every minute. If the heartbeat file is older than 60 s it ends and restarts the engine task; if the engine
  task isn't running it starts it.
- **WSL availability.** This design depended on a persistent WSL instance. The Windows build runs natively.
- **Before logon and after logout** nothing is captured (*provisional*: nobody is at the PC then).
- **Portal:** `murmurio.service` runs with `Restart=always`, backoff from 10 s to 5 min, and `StartLimitIntervalSec=0`.
  `murmurio-health.timer` runs `curl --resolve murmurio.localhost:47321:127.0.0.1 …/healthz` every minute.
- **Tests before step 8 is done:** reboot, logout, lock and resume, sleep and resume (all streams reopen, and `mono`
  jumps are handled), killing the engine (its workers must go too), a hung worker, and killing the WSL keeper.

## 6. Portal ingest (crash-safe)

- Reads `runs\*\*.jsonl` by polling (Windows writes raise no inotify events in WSL); skips non-directories; a run with
  no line for 10 minutes and no `run.end` is marked abandoned.
- Stores each **content-free** line (`events-*`, `samples-*`) raw with its envelope in typed columns; reads other
  fields when needed and tolerates unknown types. Private `transcript-*` lines never go into `line`: they only
  update `utterance` rows, so text exists in exactly one table.
  Tested on copies of the lab's 51 real content-free runs and on a fake engine.
- One SQLite transaction per batch holds the rows and the new file offsets. A trailing line with no newline isn't read.
  `(run, file, seq)` is unique.
- Spool WAVs: an `audio_job` row is written in the same transaction as the utterance. The worker transcodes to
  `<key>.opus.tmp`, fsyncs, renames to the deterministic name `<run>-<stream>-<utt>.opus`, marks the job done, then
  deletes the spool WAV. On restart: a finished `.opus` with an open job is marked done, stray `.tmp` files are
  removed, and a job whose utterance was deleted is cancelled and its files removed. Corrupt WAVs fail after 3 tries
  and are kept for inspection.
- Tombstones stop a deleted utterance or run from coming back.
- **Engine files are retired:** once every line of a closed hourly file is committed, the portal deletes the file,
  including private `transcript-*.jsonl`, so deleted text can't survive on disk. Corrupt spool WAVs move to
  `quarantine\` (outside the spool cap) and are deleted after 7 days.
- **Deletes and in-flight work:** deleting marks the rows `deleting` in one transaction. The transcode and upload
  workers re-check that state in the same transaction that finalises their work, and clean up their own output if it
  was deleted meanwhile. On start, every tombstone is reconciled: no local file, no remote object.
- `rusqlite` runs in `spawn_blocking` with `busy_timeout` 5 s; `auto_vacuum = INCREMENTAL` is set when the database is
  created; WAL checkpoints run after each ingest pass.
- Tests kill the process between each step and check that nothing is lost or doubled.

## 7. Data model (portal)

| Table | Holds | Content |
|---|---|---|
| `line` | run, file, seq, ts, mono, type, raw JSON | free |
| `run` | id, start, end or abandoned, raw start line | free |
| `utterance` | key (run, stream, utt), source, origin, tab title, ambiguous flag, lang, start and end (UTC), role, revision, words JSON, text, audio path | **private** |
| `utterance_fts` | FTS5 over text, `remove_diacritics 2` | **private** |
| `rollup_1m` | minute, metric, dimensions (instance, lang, role, source), count, sum, min, max, fixed log histogram | free |
| `audio_job`, `file_delete` | file work, done after commit | free |
| `object` | every off-load object: local path, remote key, MD5, size, state, verified at | free |
| `deletion_index` | utterance key, ts, source, app, tab title, remote keys; kept while any R2 copy exists, so deletes by range, source, app or tab title still reach R2 after local eviction | **private** |
| `line_batch` | batch id, remote key, state; each `line` row carries its batch id, set in the transaction that creates the batch, so eviction deletes exactly the rows a verified batch holds | free |
| `remote_delete` | remote key, state | free |
| `tombstone` | utterance key or run, deleted at | free |
| `event` | failovers, preset changes, errors (small, kept 365 days for the chart markers) | free |
| `ingest_offset` | file, byte offset, last seq | free |
| `setting` | key, value | free |

Rollups hold log-bucket histograms, so p50 and p95 over 30 days come out of merged buckets (within a few percent),
after the raw lines are gone. RTF is decode ms over audio ms, per instance. Only the newest revision of an utterance
counts towards final latency; every revision counts towards first-word and stable-word latency once, by word.

## 8. Retention (owner: per data type, defaults by free space)

Two kinds of storage behave differently:

- **Audio on D:** (files) frees space at once, so its window follows D:'s free space.
- **The database on the WSL disk:** that's an image on C: that doesn't shrink (`sparseVhd` is off), so deleting rows
  can't relieve C:. It has fixed windows and a size budget. Free space is read from `/mnt/c` and `/mnt/d`, not `/`.

| Data | Window |
|---|---|
| Audio, D: roomy, 200 GB free or more | 30 days |
| Audio, D: normal, 50 GB to under 200 GB | 7 days |
| Audio, D: tight, 15 GB to under 50 GB | 1 day |
| Audio, D: critical, under 15 GB | no new audio; keep what's there, delete only verified audio older than 1 day |
| Transcripts | 30 days, or less to keep the database under 4 GB |
| Raw lines | 7 days |
| Rollups and `event` rows | 365 days (a few MB a month, outside the 4 GB budget's text share) |

- **A tier drop doesn't purge everything at once.** Deletion takes the oldest verified audio first, at most 1 GB every
  10 minutes, and stops as soon as free space is back above the tier's line plus 10%. The window is a maximum, not a
  target.
- **Moving up** takes 6 hours above the line plus 10%. Moving down takes 30 minutes below it, except at critical,
  where the change is immediate. The timers are kept in SQLite.
- **C: under 10 GB:** ingest pauses raw `line` storage (rollups continue) and the overview warns.
- **Unverified data is never deleted** to make room.

## 9. Off-load to R2 (immutable objects)

- **One object per thing, never rewritten:**
  - `utt/YYYY/MM/DD/<key>.r<rev>.json`, uploaded 60 s after the final or once Q's revision lands, whichever comes
    first. Early `L` finals don't churn R2.
  - `audio/YYYY/MM/DD/<key>.opus`.
  - `lines/YYYY/MM/DD/HH-<part>.jsonl.gz`: content-free lines only, one `line_batch` each. A batch's membership is
    fixed when it's created, and its rows are evicted only once that exact object is verified.
  - `rollup/YYYY/MM/DD/<part>.jsonl.gz`, holding histogram deltas. A late update is a new part, and parts merge on
    restore.
- **Superseded revisions:** a new revision is a new object, and the old one is deleted only after the new one is
  verified.
- **Verified** means rclone reports an MD5 (from `lsjson --hash`) equal to the local MD5, and the sizes match. A
  missing hash counts as unverified. Every object is far below R2's single-part limit; uploads use
  `--s3-upload-cutoff 4.9G` and `--multi-thread-streams 0`, so they stay single-part with an MD5 ETag.
- **Deleting on purpose:**
  - One transaction: tombstones, rows marked `deleting`, `remote_delete` and `file_delete` queued.
  - The queues run after commit and are idempotent.
  - An upload that finishes after its key was tombstoned deletes what it just uploaded.
  - Tombstones are reconciled on every start (section 6).
- **Archive access.** The proposal considered optional cloud storage. Scope credentials to a dedicated bucket and decide protection and retention before enabling export.
- **Restore:** `murmurio-portal restore --from … --to …`, tested once onto an empty database before step 7 is done.

## 10. Portal pages

1. **Overview:** engine up, hung or down; capture streams (mic, apps, uncaptured elevated apps); instances (role,
   language, model, device, state, restarts); ingest lag; free space and tier per drive; R2 backlog and last verified
   object; warnings.
2. **Live:** captions per source (mic, app, Chrome with tab when known, ambiguous marked). Word confidence uses
   colour, green to yellow to red, plus underline style:
   - high: no underline;
   - medium: dotted;
   - low: wavy, with screen-reader text.

   Unstable words are lighter. Thresholds start at `p ≥ 0.85` and `p < 0.5`, then come from calibration. Colours are
   checked at 4.5:1.
3. **Metrics** (uPlot, over 1 h, 24 h, 7 d or 30 d):
   - first-word p50/p95, stable-word p95, final p50/p95;
   - RTF per instance and queue depth;
   - CPU, RAM, GPU and VRAM;
   - failovers and preset changes marked on the time axis.
4. **Records:** full-text search filtered by date, source, app, tab title and language; coloured words, audio
   playback, delete. Data held only in R2 shows a restore command.
5. **Settings:** password change; delete by range or source.

There's one SSE stream per browser tab, closed while the tab is hidden and when the session expires or the password
changes, with a 15 s keepalive and a disconnect for slow clients. On reconnect the page fetches recent rows instead
of replaying events. `modern-web-guidance` and `ui-design-review` are used, and keyboard, focus and
layout are checked in Chrome on Windows.

## 11. Security

- **Address:** `http://murmurio.localhost:47321` only, bound to `127.0.0.1`; any other `Host` gets 421. A
  `*.localhost` name is a secure context, so `Secure` cookies work over HTTP. Cookies ignore ports, so another local
  service on `murmurio.localhost` would receive them; nothing else uses that name.
- **Login:** one user, scrypt hash set from a CLI.
- **Session cookie:** `__Host-mio`, `Secure`, `HttpOnly`, `SameSite=Strict`, `Path=/`, 12 h. Sessions are in memory,
  and a password change ends them and their SSE streams.
- **Failed logins:** five in a minute lock the form for a minute.
- **Request checks:**
  - `Origin` must match on every request other than GET and HEAD.
  - Audio and SSE need the session too.
  - CSP is `default-src 'self'`.
  - `Cross-Origin-Resource-Policy: same-origin`.
- **Files:**
  - `D:\MurmurIO` gets an ACL for the owner only (`icacls`), because Unix modes don't protect DrvFS.
  - Paths read from engine files must resolve inside the engine folder.
- **Health:** `/healthz` needs no login and returns numbers only.

## 12. Privacy

This historical proposal considered optional remote storage. The development app keeps records locally. The [current records plan](plan/records.md) describes retention and deletion.

## 13. Repository

- Published under AGPL-3.0-or-later. See the [license](../LICENSE).
- Keep recordings, transcripts, databases and secrets outside the repository.
- `.gitignore` adds `*.opus`, `*.db`, `*.db-wal`, `*.db-shm` and `target/`.
- Each step gets a cross-provider review (Codex Astra) before it merges.
- `docs/format.md` will hold the line format in MurmurIO's own words.

## 14. Build order (vertical slices)

1. **Capture**: done. Mic and per-app loopback, tree de-duplication, stats (section 3).
2. **Worker**: whisper-rs on CUDA, with the CPU as fallback; WAV in, words with `p` out; worker frames, job object, VAD measured.
3. **Engine**: mic and app streams, VAD, L finals with failover and the liveness watchdog, spool, hourly run files,
   heartbeat, in-engine watchdog.
4. **Portal**: ingest with file retirement, login, overview, live captions.
5. **Streaming**:
   - interims with LocalAgreement, Q revisions;
   - Chrome tab attribution (with the marker text in pt-BR and the polling cost measured);
   - the deny list and mic bleed.
6. **Records, search, deletion**, then metrics with rollups.
7. **Retention and R2 off-load**, with the restore test.
8. **24/7**: Windows tasks, watch task, WSL keeper; reboot, logout, sleep and fault tests.
9. **Tet-a-tet API**, tiers, governor and benchmark.

Step 2 so far: `murmurio-engine transcribe` decodes a WAV on CUDA (or with `--cpu`) into words with `p`. Still to do in
step 2: the worker process with its frames, the job object, and VAD.

## 15. Open items for the owner

- **A.** *Provisional* defaults to confirm:
  - Chrome tabs identified by title, stored privately.
  - Every app transcribed except a deny list.
  - Language detected per utterance, pt or en.
  - Nothing captured before logon.
- **B.** May I install a current rclone in `~/.local/bin`?
