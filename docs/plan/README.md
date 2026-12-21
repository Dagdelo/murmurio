# MurmurIO for Windows 11

**Proposed 21 December 2026. Awaiting owner approval.** The current code captures audio and transcribes WAV files. This plan covers the work needed to leave MurmurIO running for days and use it from a local browser.

## Recommendation

Run a dedicated Windows service at boot. Let a standard-user agent capture the owner's microphone and selected application trees in the active console session. Run model workers there so a failed GPU job can restart independently. Store committed turns and metrics on local NTFS. Let the owner open the dashboard whenever needed, copy recent speech and find earlier passages.

MurmurIO and Tet-a-tet are independent products. Share reviewed code, fixtures and findings, with a separate release, data store and installation for each. For the first build I recommend the published Tet-a-tet v1.5.4 Whisper sidecar source, with its exact models and cancellation patch. Use Rust for the host. On the RTX 4090, start with Large v3 Turbo q5_0 on CUDA and Silero 6.2.0. Evaluate Nemotron streaming and optional speaker separation against that baseline.

The reference English run produced first text in 473 ms median and 605 ms p95. It exercised one playback source. The first engineering question is whether the same engine can preserve timing, accuracy and source separation on this machine with the mic and an app speaking together.

## What to approve

| Decision | Proposed starting point | Consequence |
|---|---|---|
| Availability | Start the service at boot. Capture only in the authorized owner's console session after initial opt-in. Continue through lock. Stop on switch, disconnect, logout and sleep. Reconfirm after an unclean guard shutdown when the saved state is uncertain. | History marks interruptions. Choose pause-on-lock if desired. |
| Sources | Start paused. Select the mic and application trees explicitly. Keep Chrome title storage opt-in. | A selected tree includes its children. Mixed Chrome tabs can only be labelled as ambiguous. |
| Language and fallback | Fixed Portuguese or English per source. Choose CUDA first, then a qualified Vulkan or CPU profile in Auto. Respect strict manual choices. | Test per-turn language detection, glossary and anonymous speaker labels before enabling them. |
| Audio and history | Keep detected speech clips, including failed recognition attempts. Set audio to 1, 7 or 30 days by free space, text to 30 days, raw metrics to 7 days and summaries to 365 days. | Silence and speech missed by detection have no clip. Continuous recording would require a separate storage budget. |
| Local access | Pair through the tray. Plan for a browser-trusted, installation-specific HTTPS certificate, service-owned files and Windows ACLs, with no additional application encryption for the local store. | Verify local certificate trust and cleanup before installation. Admin access and compromise of the owner session remain outside this protection. |
| Archive | Keep R2 off until the owner selects content, retention, protection and a dedicated bucket. | Local expiry is permanent. The proposed archive covers loss of D while the control ledger on C survives. |

The owner can approve the baseline and amend any row. Optional features can qualify independently. No other project needs to change for MurmurIO to ship.

## Reading order

1. [Evidence and release inventory](evidence.md) ties prior research to the source, model identities, measurements and failure reports.
2. [Engine parity and model trials](engine.md) specifies the reference, worker protocol, licensing, NeMo trials and source-sharing rules.
3. [Windows architecture](windows.md) describes process ownership, authorization, capture, failure handling and installation.
4. [Record lifecycle and metrics](records.md) defines the writer, retention, deletion, optional R2 and timing.
5. [Dashboard](dashboard.md) gives wireframes, clipboard semantics, search, playback and API behavior.
6. [Implementation order and qualification](qualification.md) connects each milestone to a demonstration and rollback.
7. [Independent review record](review.md) lists the three rounds and the closing conditions incorporated into this plan.

The first two milestones reproduce the decoder and prove the service boundary. The first end-to-end slice adds a real mic and app, live text, copy, restart and history. Qualify the complete baseline over 24 and 96 hours before unattended use.

The [earlier design](../design.md) records the original experiments and decisions. Where the designs differ, this proposal would replace its cross-project dependency, WSL requirement, production Rust binding, automatic quality pass, retention assumptions and build order after approval.
