# Dashboard specification

The owner should be able to open the dashboard, see which sources are being captured, copy a passage without waiting for speech to end, and find the same passage later. A first-time user should also be able to tell which audio will be saved before pressing Start.

## Desktop layout

Use a native Windows-hosted local web application. Build static HTML, CSS and a small TypeScript or JavaScript client served by Rust with axum. Prefer native controls and a local, pinned chart library such as uPlot backed by a table. Keep assets local. Start at Live after login. The diagrams below use invented records.

```text
MurmurIO       Live     History     Metrics     Settings       Listening  [Pause capture]
Mic and 2 apps    Whisper Turbo · CUDA    Audio saved · 7 days     [Manage sources]

All sources ▾    All speakers ▾    Both languages ▾                    [Pause updates]
[Copy new · 2]  [Copy all…]  [Copy selected · 1]  [Copy speaker…]  [Copy source…]

  Time       Source             Language    Transcript
☑ 10:02:10   Microphone         English     I'll send the drawings this afternoon.
☐ 10:02:13   Browser · Mixed    Portuguese  A entrega ficou para sexta.
  10:02:16   Meeting · Spk 2    English     The last section…                 Preview

1 selected · 3 newer lines                                   [Go to latest]
```

Keep capture state and its primary control visible at every width. Show a textual state for each source, actual processor, fallback and a recording indicator even when updates are paused. Distinguish "Pause capture" from "Pause updates". The first stops all recording and transcription through the [service barrier](windows.md). The second freezes the reading position while capture continues. A disconnect hides private content and changes the status to "Disconnected · capture status unknown" and points to the tray stop action. Never infer that capture stopped from a missing HTTP reply.

```text
History   [Search words…]   [Today ▾] [Source ▾] [Speaker ▾] [Language ▾] [Clear filters]
12 matches · Local time                                                 [Copy results…]
10:02:10    Mic       I'll send the drawings this afternoon.                   [Open]
10:15:03    Meeting   The drawings were approved.                              [Open]

Selected passage   10:02:10 · English · 4 s                    [Copy] [Delete…] [Close]
Audio available     [Pause capture and play]                          0:00 ───── 0:04
```

History supports date/time range, app, source, speaker within its generation, language and optional private tab title. Debounce input and cancel superseded requests. Keep the current filters and focus across page changes. Show context around a result with a stable row anchor. Use server-side keyset pagination in pages of 100. Keep no transcript, query, title or speaker alias in URLs or browser storage. Display time zone and local date. For ambiguous local times show offsets.

Playback is explicit. Verify the row's current revision, authorization and availability first. Offer a combined pause-and-play action. For the first release require a confirmed global pause for all playback. Acquire a service-side playback lease before delivering bytes. Serialize this with Resume from every tab and the tray. A pending or active player blocks Resume. End playback on explicit stop, close, deletion, access loss or interruption and stay paused. Use one short clip at a time, native keyboard-accessible controls and a nearby text transcript. Revoke object URLs on teardown. Require stop confirmation before releasing the lease. If the client disappears, keep the pause and warn on the next explicit Resume that previously delivered audio may still be playing. Require the owner to confirm it has stopped.

Show "Audio expired", "Awaiting conversion", "Archive only" or "Unavailable" with a valid next action. Never auto-download a remote clip.

## Live rows, speakers and confidence

- Keep final rows in capture order across streams with a stable ID tie-breaker. Show each open utterance as a separate, nonselectable preview. Replace it with a final in place. Keep the last 500 finals mounted, page older rows, and preserve an explicit selection across virtualization. Pause auto-follow when a reader scrolls back, selects text or focuses an older row. Count new lines and let the reader return explicitly.
- Offer native row checkboxes, Shift range selection and direct text selection. Ctrl+C copies an ordinary text selection first. With row focus and selected rows it invokes Copy selected. Preserve browser shortcuts and editing keys in fields. An incoming correction waits visually while a row is selected. Indicate pending changes, apply them on release and offer deliberate recopy. Deletion or lost access clears the protected row immediately.
- Source, tab and speaker are distinct. "Browser · multiple tabs" means attribution is ambiguous. "Speaker 2" is anonymous within this source and speaker generation. Mark pending, unknown, mixed or omitted spans. A single row may contain several speakers. Allow session-local aliases and multiple speaker filters, with text alongside color. Treat aliases as private. Clear them on restart or generation change.
- Present the lab's green, amber and red confidence bands with no underline, dotted and wavy underlines plus accessible text. Calibrate per engine and language against held-out data. Before calibration label a score as a model score and keep bands off. Missing confidence is unknown. Show preview stability separately. Provide a plain-text mode.

## Clipboard contract

Port the useful behavior of `TranscriptStore.ts:97–110, 178–189, 214–235, 258–291` at v1.5.4. Extend it to a store that can outlive the browser. Each final gets a monotonically increasing `final_seq` when first committed. Revisions retain it. Use a server-stored cursor for this owner and database generation. Initialize at zero. Changing filters, opening history or reconnecting cannot move it.

| Action | Snapshot scope | Cursor |
|---|---|---|
| Copy new | All retained finals beyond the cursor through the captured high-water mark, across sources and filters | Advance only after successful copy of the complete snapshot |
| Copy all | Every retained final through that mark. Show dates, count and the all-source scope before copying. | Same rule |
| Copy selected / passage / results | Explicit rows or the full filtered result at preparation time, in reading order | Preserve |
| Copy source | Selected source within the stated time and filter scope, including unlabelled text | Preserve |
| Copy speaker | Stable matched spans for the chosen speaker within the displayed scope. Preview omitted mixed and uncertain passages and allow whole rows separately. | Preserve |

1. Capture the scope, database generation, current cursor, final high-water mark and revision IDs. Format plain text in reading order with local date/time, source, speaker if known and the exact displayed words. Preserve punctuation, accents and safe line breaks. Preview the row count, time range, omitted spans and any expiry gap. Prepare only the requested data. If a selection refers to an older revision, offer "Show latest" and require a fresh selection. Ordinary local text selection remains a browser operation outside the managed copy cursor.
2. For a large request, prepare numbered parts no larger than 1 MiB UTF-8 at row boundaries. Present one part per user action, with a chance to paste before copying the next. Pin row IDs, text revisions, speaker generations and label revisions, with aliases frozen in the client. Allow one preparation per login, two per owner. Bound preparation to 100,000 rows and 16 MiB of metadata per owner with a five-minute idle and 15-minute absolute expiry. For a larger Copy all or Copy new offer consecutive, explicitly scoped final-sequence ranges. Only a contiguous prefix starting at or before the prior cursor plus one can advance it. Each user-approved range is a separate operation. For filtered copies ask for a narrower range. Materialize membership in short read batches with a fixed upper sequence and mutation counter. Restart if membership, labels or text changed, ignoring later new finals. Release every reader between batches and revalidate access before each part. Never silently truncate. A correction invalidating an unseen part requires a refreshed preview.
3. Use a focused user action for `navigator.clipboard.writeText` once data is ready. Report "Copied 12 lines" or a visible failure in a polite status region. On denial offer a selectable read-only block and manual copy. A manual copy leaves the cursor intact. No automatic clipboard writes. [Clipboard API](https://developer.mozilla.org/en-US/docs/Web/API/Clipboard/writeText)
4. After each successful write, acknowledge the exact issued part with its preparation ID and ordinal. Accept idempotent repeats of the last receipt, deny a skipped part, wrong scope, session or revision, and never trust a client-supplied high-water mark. Only after all parts have succeeded does the server commit progress. The server computes `max(previous, prepared_through)`, scoped to that owner and generation. Reject a stale preparation after logout, purge or store replacement. A lost acknowledgment can cause a repeat. Explain "Copied, progress unconfirmed" and provide a safe retry. A cancelled part, clipboard error or out-of-order tab completion can never skip new rows. An expiry or deletion before copy is reported as unavailable. Store a count and boundary of expired uncopied rows without their text.

## Metrics and settings

Use a single time selector for 15 min, 1 h, 24 h, 7 d, 30 d or custom history. Default bins are 1, 5, 60, 360 and 1,440 minutes respectively. Preserve selection on manual Refresh. Each form submission must emit exactly one window value. Use the same backend query for a chart and its readable table. If storage has coarsened the requested data, show the actual bin width and coverage and forbid interpolation of missing fine detail. Keep a single in-flight request, 10 s refresh when visible, pause, bounded backoff and a timestamp for stale data.

```text
Metrics     [1 hour ▾]  [All sources ▾]  [Whisper ▾]  [Refresh]  [Live updates ✓]
             p50       p95       peak       samples      coverage
First text   460 ms    615 ms    1020 ms    74           98.7%
First final  470 ms    630 ms     880 ms    74           98.7%
[Latency over time, with a gap and a restart marker]                [Show table]
[Queue and dropped audio]    [CPU and GPU]     [Storage and retention]
```

Group timings by engine, model, actual backend and source class. Show latest, median, p95, maximum, count, coverage, partial windows, missing samples and raw versus estimated percentiles. Include first and stable word, endpoint, queue, decode, RTF, commit, browser delay, device load, memory, disk headroom, failovers, errors and gap markers. Give every graph a textual summary and table. Keep lab accuracy in a separate view with its corpus and profile. [Metric definitions](records.md)

Settings lists active and unavailable sources, scope by process tree, language, chosen and effective model/device, confirmed retention per type, remaining days, local usage, deletion status and optional archive health. Preview the effect before changing scope or shortening retention. Pause changes take precedence over optimistic updates. The deletion dialog shows counts and dates, defaults focus to Cancel and returns focus to the invoking control or next result. An empty installation opens source setup. An empty search offers Clear filters. A missing model offers a verified setup action. Never hide records because capture is offline.

## Local access and API

Serve HTTPS exclusively over `127.0.0.1:47321` on Windows. Use a unique installation hostname such as `murmurio-<random>.localhost`. Accept only its exact SNI, Host, port and origin. Verify loopback resolution in both browsers. Use `SO_EXCLUSIVEADDRUSE` before bind. On conflict keep the dashboard unavailable and inform the agent.

A port reservation ends at service shutdown. Require an authenticated TLS origin even after restart. With owner approval, provision a unique non-CA server-auth leaf with the exact DNS SAN, a protected private key usable only by the service and trust for that exact certificate in Windows Local Machine Trusted People. Record the certificate fingerprint. Validate trust, rotation, offline use and removal in milestone B. Trust no general signing authority for this feature. If browser policy rejects direct leaf trust, require a supported locally trusted certificate for that hostname before enabling the web UI. Never fall back to HTTP or an ignored warning. Remove only the installation's own trust entry and key on uninstall. [Chrome trust integration](https://chromium.googlesource.com/chromium/src/+/main/net/data/ssl/chrome_root_store/faq.md) · [Service worker interception](https://developer.mozilla.org/en-US/docs/Web/API/Service_Worker_API)

Serve no private data before login. Use same-origin assets, restrictive CSP including `frame-ancestors 'none'` and `worker-src 'none'`, no CORS, no-store, no-referrer, nosniff, and plain text rendering for all untrusted content. Check Origin on mutations. Refuse alternate hosts and cross-origin events. [Windows socket guidance](https://learn.microsoft.com/en-us/windows/win32/winsock/using-so-reuseaddr-and-so-exclusiveaddruse)

For one personal PC, recommend pairing via the verified tray agent. The service generates a one-use random code shown only on the unlocked owner desktop after "Open dashboard". Use at least 10 decimal digits, 60 s expiry, at most five guesses per minute and invalidation after success. Rate-limit both issuance and validation. Require an unlocked, active owner console with a healthy guard at issuance and exchange. Invalidate outstanding codes and sessions on lock, user switch, disconnect, guard loss or service restart. Recheck the owner logon and lock generation atomically at exchange, including after unlock. The agent opens the fixed URL only when the service confirms the listener. Exchange the code for a random 256-bit opaque bearer token bound to the owner's logon and service epoch. Hold it in tab memory only. Re-pair on reload. A bearer avoids cookies being shared across ports.

Require explicit authorization on every private fetch including audio and streams. Revoke on logout, lock, loss of the owner logon, service restart or 12 h expiry. Login is independent of capture leases. Pause, an engine restart and a source change must leave authorized history and Resume available. Clear rows, aliases, pending fetches, object URLs and snapshot handles on loss of authorization. Never log bodies, codes, tokens or search terms. Local administrators and malicious code already running as the owner are outside this isolation boundary.

| Versioned route under `/api/v1` | Contract |
|---|---|
| `POST /session` and `DELETE /session` | Pair and sign out. Return generic failures and rate limits. |
| `GET /state`, `GET /events` | Snapshot with service epoch, policy version and event cursor. Stream bounded typed events via authenticated fetch using SSE framing, including state, turn, gap, delete and invalidation. |
| `POST /history/search`, `POST /playback`, `DELETE /playback/{id}`, `GET /turns/{opaqueId}/audio` | Bound filters, stable page token, valid generation and per-read permission. Return one clip. No user paths. |
| `POST /copy`, `POST /copy/{id}/part`, `POST /copy/{id}/ack` | Prepare, revalidate each part and record completion idempotently. |
| `POST /control`, `PUT /settings` | Expected policy version, request ID and a closed command set. Return committed status or pending operation ID. A stale write cannot undo a pause. |
| `POST /deletions/preview`, `POST /deletions`, `GET /operations/{id}` | Expiring preview scoped to exact targets, explicit confirmation, durable progress. Re-preview if scope changed. |
| `POST /metrics/query` | Bounded windows, allowed dimensions, units and coverage. |

Use a consistent snapshot plus cursor and a bounded in-memory event backlog. Replay strictly newer events from the same epoch. Maintain a monotonic privacy version per store. A purge or expiry increments it in the transaction that hides the data. Carry that version on snapshots, responses, live events, copy parts and audio. Apply a version change even to a visible, connected tab with paused visual updates. On invalidation, discard in-flight reads, prepared parts and selected rows, revoke media, bump the client generation and refetch. Check the generation and privacy version immediately before display, managed copy or playback. If a response reveals a missed invalidation, clear first. Drop older versions and refuse stale mutations at the server. On a gap, overflow, stale cursor or resume after a hidden tab, refetch the authorized snapshot. Never expose a deleted row from a replay cache. Coalesce previews, disconnect slow readers, send 15 s keepalives and bound connections per login.

At disconnect, missed heartbeats for 30 s, page hide, freeze, back-forward cache entry or loss of authorization, immediately conceal private panels, stop media, clear selections and prepared buffers, abort requests and increment a local generation. Discard even successful responses from earlier generations. Resume only after fresh authorization and a new snapshot including deletion state. Require re-pairing after service restart. A frozen tab or previously delivered byte cannot be remotely erased. Clear again on restoration before revealing content. Pausing visual updates must keep access and deletion events active. [SSE format](https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events/Using_server-sent_events) · [Local secure contexts](https://developer.mozilla.org/en-US/docs/Web/Security/Defenses/Secure_Contexts)

## UX checks for the implementation

Target current Windows Chrome and Edge. Exercise 1,280×720 and 1,920×1,080, 200% zoom, long process names, PT/EN text, keyboard-only operation, Narrator, reduced motion and forced colors. Use semantic headings and tables, visible focus, named scroll regions, controls at least 24 CSS pixels and text contrast at least 4.5:1. Keep the tab order and reading position stable. Announce state changes and copy results without reading every interim aloud. Pause auto-updates on request. [WCAG guidance](https://www.w3.org/WAI/WCAG22/Understanding/pause-stop-hide.html)

Use synthetic fixtures for empty results, stalled workers, lock during copy, refresh failure, late speaker tags, stale responses after deletion, denial, concurrent tabs, 20,000 rows and multi-part copy. Verify Refresh with native and enhanced form paths. Include clipboard permission denial, skip or replay of a part, label changes, bounded preparation under concurrent writes and exact plain-text output. Prove that lock and deletion during a hidden or disconnected tab cannot redisplay stale rows. Try a different local listener before installation and during restart, including a prior HTTP service worker. Reject a certificate mismatch. Issue a code, lock the session and attempt exchange both during lock and after unlock. Race visible search, copy and audio requests against deletion or expiry from a second tab. Deliver the older responses last and check that no protected content reappears. Test tray and second-tab Resume during playback, agent restart while paused and a lost stop acknowledgment. Capture real layouts and focus behavior when the UI exists. These wireframes specify interactions for review.
