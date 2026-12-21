# Windows service and capture

I recommend a Rust service registered with the Windows Service Control Manager (SCM) and one standard-user agent in the owner's active console session. SCM owns the service lifecycle. The service owns capture authorization, the record of what ran, storage and the web endpoint. The agent owns Windows audio and GPU resources. The browser can close for days without interrupting transcription.

```mermaid
flowchart TD
  subgraph Zero["Session 0 · Windows service"]
    SCM[Service Control Manager] --> S["MurmurIO service<br/>policy, leases and health"]
    S --> W["Single writer<br/>records, jobs and metrics"]
    W --> DB[(SQLite and FTS5)]
    W --> A[Private audio files]
    S --> H[Loopback dashboard API]
    H --> W
  end
  subgraph User["Owner's console session"]
    T[Interactive logon task] --> G["Agent<br/>tray, lease and job handle"]
    G --> E["Rust engine<br/>capture, clocks and scheduler"]
    M[Default microphone] --> E
    P[Selected process trees] --> E
    E <-->|stdio| D[Whisper worker]
    E <-->|optional| N[Streaming and speaker workers]
    B[Local browser]
  end
  S <-->|local control pipe| G
  E -->|bounded data pipe| W
  B <-->|authenticated loopback| H
```

Use the existing Rust workspace. Factor `crates/engine/src/{capture,sessions}.rs` into the engine's library so the probe and the session engine share one capture implementation. Keep the existing CLI. Add a service executable, a small owner agent and a supervised engine mode. Keep native speech dependencies out of the service and agent. A long-running system service must survive logoff, a hung GPU, a broken dashboard and an empty model folder.

## Why split the processes

| Alternative | Benefit | Limitation |
|---|---|---|
| All audio and UI in Session 0 | One process to install | Direct interaction with a user's desktop is unavailable. Default endpoint loopback can include sound from other sessions. Mic permissions, user devices, GPU selection and Chrome UI attribution would need different guarantees. |
| Logon task alone, WSL portal | Closest to revision 5. Easy access to the owner desktop. | No SCM lifecycle before logon. WSL startup, interop, cross-filesystem ingest and a keeper process become availability requirements. |
| LocalService plus owner task | Native boot and recovery. Capture has the user's device and desktop context, without a privileged token launcher. | Requires verified local IPC and explicit session transitions. This is the proposed design. |

Microsoft documents separate interactive clients, cross-session endpoint mixing and per-tree loopback for build 20348 onward. The split deliberately scopes capture to the owner. A service can technically receive some loopback audio. Launching the helper through `WTSQueryUserToken` would require LocalSystem and a powerful privilege. [Interactive services](https://learn.microsoft.com/en-us/windows/win32/services/interactive-services) · [Loopback](https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording) · [Process sample](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/) · [Token requirements](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsqueryusertoken)

## Lifecycle and authority

Install one automatic-start, own-process service as LocalService with a per-service SID. Give the service SID access to its protected settings and data roots, including temporary files. Use read-only, administrator-owned executables. Grant the selected owner query access to service status. The installer binds the owner by SID chosen explicitly before elevation. Avoid trusting the elevating account, display name, environment or whoever logs in first.

Install one task for that SID using `InteractiveToken`, least privilege, at logon, with a periodic one-minute retry trigger while logged in, `IgnoreNew`, `ExecutionTimeLimit=PT0S`, no idle requirement and explicit battery policy. The task launches the guard, which stays in the tray and waits if the service is unavailable.

On intentional service stop the guard releases its job and stays idle. For uninstall or upgrade, disable task triggers first, exit the guard, verify exit and drain jobs before replacing files. The task restarts a dead guard. The installer also grants the service SID narrowly scoped permission to query and stop this one task instance. Verify the exported task and survival beyond Windows' usual 72-hour limit. [Interactive token](https://learn.microsoft.com/en-us/windows/win32/taskschd/taskschedulerschema-logontype-simpletype) · [Time limit](https://learn.microsoft.com/en-us/windows/win32/taskschd/tasksettings-executiontimelimit) · [Service SID](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/ns-winsvc-service_sid_info)

The service keeps durable `desired = paused | listening`, a monotonic policy version, and explicit approved sources. Installation starts paused. The owner's first start confirms source scope and retention. Show that whole application trees may include other people and that local recordings persist. Include the active sources, storage window and a Stop control in the tray. Keep auto-enable off for newly discovered trees.

Keep a second, restrictive stop latch in the owner's protected local profile. Before starting an engine, the guard reads both stores. A missing or corrupt latch means paused. Every guard begins a capture period by durably marking it active with its nonce. A replacement guard finding an abandoned active marker requires explicit rearming.

On tray Stop, close local ingress immediately, persist the stop latch even when the service is absent, and reconcile at reconnect. If the write fails, terminate the job and retain the dirty marker. A stop takes precedence over saved listening. Only an explicit resume after durable reconciliation clears it. For a clean logout or shutdown persist the prior permitted state after verifying teardown. A model crash keeps the authorized capture generation when continuity holds. Engine loss creates a new generation and recovers automatically under the same healthy guard. Unexpected loss of the guard itself prioritizes a verifiable stop and may require manual rearm. Effective capture requires healthy storage, a current lease, the chosen SID and the active local console session. No other product's permissions authorize recording. Display a persistent tray indicator and a stop action even when the browser is closed.

```mermaid
stateDiagram-v2
    [*] --> Waiting
    Waiting --> Paused: saved pause or first setup
    Waiting --> Starting: owner eligible and listening requested
    Paused --> Starting: owner resumes while eligible
    Starting --> Listening: source and worker ready
    Listening --> Degraded: device or worker loss
    Degraded --> Listening: fresh progress confirmed
    Starting --> Stopping: eligibility lost
    Listening --> Stopping: pause or session change
    Degraded --> Stopping: pause or session change
    Stopping --> Paused: stopped and pause saved
    Stopping --> Waiting: stopped and waiting for owner
    Stopping --> Fault: stop unconfirmed
    Fault --> Waiting: old job confirmed gone
```

| Transition | Required outcome |
|---|---|
| Boot, service restart, no owner | Load policy and recover unfinished writes before issuing a lease. Report waiting, paused or storage fault. Capture starts only after verified owner sign-in and saved permission. |
| Logon, unlock or reconnect | Reconcile current session state and owner, regardless of notification order. Start a fresh run and stream generations only when returning from a stopped interval. Preserve an authorized source that continued through lock. Never replay a prior session's audio. |
| Lock | Proposed default is continued capture for an already authorized local console session. Invalidate browser access, suppress all titles, show the locked interval in history and preserve pause. Offer pause-on-lock. If identity or session state becomes uncertain, stop. |
| Switch user, disconnect, RDP takeover or logoff | Invalidate the old lease, close capture, discard open audio and pending inference. Other sessions remain excluded. Require a fresh verified console session before restarting. |
| Sleep, hibernate, clock change | Stop before suspend if notified. On wake invalidate pre-sleep generations even if suspend was missed. Reopen devices, re-anchor clocks, show the gap. A wall-clock adjustment alone updates the UTC mapping. |
| Pause or remove a source | Close ingress first, invalidate affected results and archive work for uncommitted turns, cancel queued jobs and clear rings, VAD, prompts and speaker caches. Keep committed history until deleted. A manual pause survives restart. |
| Service stop, shutdown or upgrade | Stop new leases. Drain committed work within the SCM deadline, close jobs and retire browser sessions. A clean stop must never trigger recovery actions. |

Handle session and power events with `HandlerEx`. Queue reconciliation promptly and query actual state at startup, each lease renewal and after resume. Use the active console ID and both endpoints' session checks. Maintain a per-session guard registration with the service even when capture is paused so history and login keep working. Test access to required WTS information under the installed account early. Unknown returns, disconnected consoles and denied queries prevent a lease. The agent can query its own lock state. Validate lock policy and pause before resuming. [Service controls](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nc-winsvc-lphandler_function_ex) · [Session queries](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsquerysessioninformationw)

## Boundary between the service and the owner

### Authenticate the peer

The service creates local-only, first-instance named pipes. Apply an explicit DACL with the service SID and owner SID, deny remote clients, restrict client access to the data and synchronization rights it needs. Avoid generic write that grants creation of another pipe instance. Require the owner logon SID for session-specific pipes.

The client verifies the server PID against the running SCM service and checks the protected image. The service checks client session, SID and logon SID on an identification-level security context after reading the handshake, reverts immediately and fails closed on any error. Bind the data pipe to the registered child process handle, creation time and session. Check PID reuse and server restarts. [Pipe security](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights) · [Pipe creation](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createnamedpipea) · [Server PID](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeserverprocessid) · [Client session](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeclientsessionid)

Negotiate version 1 on a bounded control channel. The guard reports session, build, supported features and its current boot nonce. Reply with policy version and limits. After validating a single engine child, issue a new random lease bound to this connection, service epoch and session. Pass capabilities in memory. Require a 1 s renewal and expire within 3 s of lost contact. A separate bounded channel carries private events, audio chunks, receipts and credits so a slow disk cannot block a stop. Use OS randomness and platform authentication. Reject arbitrary paths, URLs, commands, impersonation requests and unknown mandatory fields.

### Own the process tree

The guard creates the engine suspended with `STARTUPINFOEX` and `PROC_THREAD_ATTRIBUTE_JOB_LIST` so the kernel assigns its kill-on-close job atomically at creation. The guard holds the sole, non-inheritable job handle and monitors actual loop progress. Descendants stay in the job. Use the same atomic assignment for nested worker jobs. Inherit only explicitly listed child handles. Verify nesting under Task Scheduler before resuming the child. A launch or nesting failure prevents capture. [Process creation attributes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute) · [Job objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)

The engine enforces its own monotonic expiry on capture, job dispatch and every output. Lease renewal carries the service's absolute deadline on the common Windows clock. Never extend the deadline on receipt of a delayed packet. Each renewal requires guard and engine control-loop progress. A waiting or quiet stream can report healthy progress without speech.

### Stop before rearming

Serialize policy changes with the record writer. On pause, immediately close the service acceptance gate and schedule a durable version change. Broadcast cancellation without waiting for disk or inference. Acknowledge paused only after the new policy commits, capture closes and affected jobs acknowledge reset or exit. Issue forced termination early enough to meet a 2 s stop deadline, starting escalation after 1 s without acknowledgment. If a shared worker must die, discard pending work for the paused or removed sources. For other sources whose lease, permission and capture continuity remain valid, preserve capture generation and turn IDs, and resubmit retained audio with a new worker generation and request IDs. Start a fresh capture generation only where continuity cannot be established. On missing proof display "Stop unconfirmed", quarantine the lease, forbid replacement and escalate via the guard. If pause cannot persist, surface that failure and require explicit rearming on uncertain recovery. Keep the tray's immediate local stop available during service failure.

For each affected source, a stale lease, pause, deletion fence or older generation wins over a late write. A source-level stop changes only that source's authorization. Keep the lease and generation for unaffected sources. A global stop fences all streams. Persist only completed turns accepted before the fence. On service or pipe loss clear volatile work, mark an unclean run on recovery and reconnect with a new epoch. Do not silently acknowledge uncommitted output. [Persistence rules](records.md)

Before accepting a lease, require a kill path independent of the guard. The guard grants the service SID query-limited, synchronize and terminate rights on its own process. The service opens and retains that handle after matching the pipe PID, creation time, installed image, logon and task instance. The engine similarly grants query and synchronize access so the service can verify its exit. Never kill a PID supplied in an application message.

On stop timeout, missing lease progress or a frozen guard, terminate the verified guard through its retained handle. Closing the last job handle kills the engine tree. Confirm teardown before replacing it. If the service itself restarts, use the task's scoped stop right to clear a stale unresponsive instance, verify exit and reconcile the dirty marker before a new lease. Prove these rights, nested job cleanup and frozen-pair recovery in B. Block capture if supervision cannot be established. [Process access rights](https://learn.microsoft.com/en-us/windows/win32/procthread/process-security-and-access-rights) · [Task instance stop](https://learn.microsoft.com/en-us/windows/win32/taskschd/runningtask-stop)

## Capture and attribution

1. In a multithreaded COM apartment register endpoint changes and per-device session notifications, initialize enumerators with `GetCount` and reconcile snapshots continuously. Re-enumerate after changes and every 5 s as a backstop. Keep callbacks short. Track default mic separately. Reopen only affected streams on device invalidation or audio-service restart. [Session notifications](https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessionmanager2-registersessionnotification)
2. Resolve each candidate by owner, session, approved application identity, live process handle, PID and creation time. Keep that handle while active and revalidate around activation. Maintain disjoint selected roots. Collapse an approved descendant into its approved ancestor, identify the covering tree in the UI and recompute on births, stops and PID changes. Stop old readers before activating replacement coverage. If ancestry is ambiguous, refuse overlapping candidates and explain the exclusion. The current binding's success path can hide `AUDCLNT_S_NO_SINGLE_PROCESS`. Preserve that status before admitting a session. Deny unknown, shared, protected, inaccessible or unapproved origins. Never substitute the full mix. [GetProcessId](https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessioncontrol2-getprocessid)
3. Process loopback covers descendants. The permission unit is the **whole tree**. Preview that scope before enablement. A parent cannot honor a strict independent child exclusion. Reject incompatible policies before opening it. For a tree whose descendants cannot be accepted together, require an isolated instance or leave it off. Stop on identity or policy changes. Exclude MurmurIO's own processes. A particular app's audio permission stays local to MurmurIO.
4. Start with the default mic plus eight selected app roots open at most. Persist priority and show additional candidates as waiting. Open idle selected endpoints to protect onsets. Offer each packet's sequence, QPC timestamp and reliability flags to a bounded per-source producer queue. Normalize silent packets to zeros, clamp non-finite input safely and test signed-16 conversion. Keep a 30 s ring, about 0.96 MB per source for PCM16. The audio callback never waits for model, UI, database or disk.
5. Keep independent sample clocks and UTC anchor records. Compare packet start to expected end in time units. The device frame index can use another rate. Count timestamp errors separately. On overrun or true discontinuity, record lost or unknown ranges, cut the turn and start a new generation. Silence is valid data. Test injected impulses, two streams, mute, hotplug, shared roots, PID reuse and elevated apps.
6. Chrome's measured audio service mixed all tabs. Poll UI Automation only during audible Chrome intervals, initially every 500 ms in a disposable, time-limited helper. Associate a private title only when the user enables it and one matching tab remains unambiguous over the entire turn. Mark switches, stale observations, multiple tabs, unknown locales and lock as ambiguous or unknown. Test pt-BR and en-US markers, CPU cost, browser restarts and inaccessible windows. Actual tab-separated capture would require an isolated browser process or an explicitly invoked [Chrome tab capture extension](https://developer.chrome.com/docs/extensions/reference/api/tabCapture). Never use an inferred tab label to enforce an exclusion.
7. Flag likely microphone bleed by aligned duplicate text within 1.5 s and let the user show it. Keep both originals. Before playing retained audio through the browser, warn if that browser tree or mic is active and offer pause. Prevent recursive recording by requiring an acknowledged pause for in-dashboard playback on a monitored path, including the mic. Resume explicitly.

## Recovery, workload and maintenance

- One scheduler owns all pressure decisions. Give final jobs fair turns across sources ahead of previews. Keep one in-flight decode per Whisper process, one replaceable preview and at most two pending finals per source. Copy bounded PCM only at dispatch or final enqueue. Expire work older than its ring or 30 s, settle once as an explicit gap, then advance. Retry a valid failed final once within deadline. On an ordinary worker restart within the same lease, preserve bounded active and queued turn audio, capture generation and turn IDs. Remap pending requests to the new worker and keep terminal outcomes. For an open turn, rebuild VAD from the valid ring with a known base sample, suppress duplicate boundary events and resume only if continuity can be established. Otherwise close with a counted gap and create a fresh capture generation. A policy change always clears pending work for the sources it revokes.
- Start with one Turbo worker. Compare one and two simultaneous speaking sources before increasing load. Nine open endpoints do not imply nine real-time speakers. For overload shed quality, speaker work and optional previews in that order. Stretch previews to 750 then 1,000 ms, then finals only. Step down if depth exceeds three for 10 s, a fresh final exceeds 8 s or free VRAM drops below 20%. Require a fresh final before the next latency-based downgrade. Recover one step after 60 s below thresholds with an empty queue and at least 25% free VRAM. Track actual demand, thermal load and co-running Tet-a-tet using independent system counters. Never change the other application.
- Monitor reader pings, VAD replies and decode completion separately. Use the reference ping timers with a 250 ms check interval in the live worker. Finish the reader check within 6.5 s and require earlier progress for an active decode. Require VAD progress within 2 s of submitted input. Keep the 30 s decode ceiling for reference replay only. For the live GPU profile cap a stalled decode at `min(5 s, max(2 s, 4 × measured p95))` per model, device and length bucket. Treat an unmeasured bucket as unqualified.
- For a first isolated freeze budget at most 6.5 s including monitor jitter, then 0.5 s termination, 1 s backoff, 2.5 s warm-up and 1.5 s to first fresh text. For a crash use immediate exit notification, 1 s backoff, 2.5 s warm-up and 1.5 s to first fresh text. The measured end-to-end limits in qualification control admission. Burst faults follow the breaker instead. A PONG cannot clear a decode timeout. Count warm-up separately. On faults restart with 1, 2, 5, 10 and 30 s backoff capped at 30 s. After three failures in 180 s suspend that profile for five minutes. Reprobe on a bounded fixture. Restore only after a healthy result. Never automatically retry malformed packages.
- In automatic mode use only prequalified, installed profiles, preferring CUDA, then Vulkan, then Small CPU if it passed. Switch at a new turn. If none qualifies, show the interruption and retry the healthy-set check every 30 s. For strict manual choices keep the selection and show degraded state. No silent CPU fallback. Kill a stalled engine through the guard. If guard replacement needs rearming, report ready-to-resume while keeping capture paused.
- Use SCM recovery for service crashes with 5, 15 and 60 s delays. Require an independent watchdog thread to terminate the service if the control loop fails to advance for 10 s. If all service threads freeze, both user processes must expire their leases independently. Offer the following administrative recovery action for this case.

### Recovering a frozen service

The tray can request elevation for a fixed installer repair action. Keep query-only rights for ordinary users. The elevated tool obtains its own handle to the dedicated process before requesting a stop. Confirm the registered own-process service, expected protected image and signer, service SID, process creation time and a valid running PID. Recheck SCM identity while holding the handle. Refuse a shared process, inconsistent identity or an unverified pending-state PID.

Send a normal stop with a bounded controller wait. Allow up to 30 s for a blocked control dispatch and 10 s for a responsive service to stop. If the verified process is still frozen, terminate only through that retained handle and wait for its exit. Reconcile SCM recovery before requesting a single start if still stopped. Fence prior leases, confirm the old guard and jobs are gone, recover the journal and respect the stop latch. If exit cannot be confirmed, keep capture fenced and require administrative repair. [Service PID validity](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-queryservicestatusex) · [SCM dispatch](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-controlservice) · [Process exit](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-terminateprocess)

### Installation and rollback
 Distinguish absent audio, genuine silence, blocked disk and compute stalls.
Install and update with an elevated, signed installer. Preflight NTFS paths, administrator-controlled parents, volume identity, ACLs, free space, model manifests, VC runtime dependencies and service/task permissions. Reject unexpected reparse points. Stage side by side, stop leases and drain before schema migration. Keep the prior verified binaries and a consistent database snapshot. Validate upgrade and rollback offline before allowing writes.

Keep additive schema migrations readable by the prior version through the rollback window. After accepting any new data, roll back the binary over the current store only if compatible. Otherwise stop, preserve the current store, and repair forward. Never replace acknowledged data with the earlier snapshot. Give failed starts a visible reason. Uninstall disables the task, stops the service and jobs, unregisters components and preserves records unless the owner separately requests deletion.
