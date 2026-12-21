# Planning review, 21 December 2026

**Ready for the owner's decision.** I applied the reviewers' final corrections and added the required regression cases to the plan. The acceptance tests describe future work. No live service, recording or dashboard was created as part of the review.

OpenAI GPT-6.3 Astra drafted the proposal. Seven fresh GPT-6.3 Astra sessions reviewed it independently in three rounds. Two fresh Anthropic Claude Opus 5.5 sessions provided the additional cross-provider review. Both used the top model tier. The Astra sessions had read-only access to the brief, documents and local source. Opus reviewed the supplied text.

| Round | Independent verdicts | Resolution |
|---|---|---|
| 1 | Astra Windows, speech, and data/UX reviewers each requested revision. | Added independent guard termination, a persistent stop latch, disjoint app trees and authenticated HTTPS. Defined natural EOF, reference vectors, annotated scoring and fault budgets. Separated playback from capture authorization, bounded copy snapshots and introduced a deletion ledger, diagnostics budget and 365-day capacity test. |
| 2 | Two new Astra sessions and Opus requested revision. | Added privileged recovery for a frozen service and atomic assignment to jobs. Required session checks at pairing and a privacy version for deletion races. Scoped durability to an intact local store, gave stores a generation and separated capture identity from worker attempts. |
| 3 | Astra architecture passed. Astra data gave a conditional pass. Opus passed store identity and requested one change to shared-worker cancellation. | Applied both closing conditions below. The final edits received an author check against those conditions after the third round. |

## Closing conditions

1. **An old snapshot must never resurrect a later purge.** Activating a new store on C permanently retires all prior local snapshot generations. Only current-generation local snapshots can enter restore. Retain the mapping to any original remote objects so a later purge reaches them too. The regression restores A into B, purges text and audio in B, then retries A. See [delete and restore](records.md#delete-restore-and-archive) and [recovery tests](qualification.md#storage-and-recovery).
2. **Stopping the mic must preserve an unaffected app's turn.** Killing a shared worker invalidates its replies. Keep the other permitted stream's capture generation and turn ID when continuity holds. Resubmit with a fresh worker generation and request ID. The regression requires no further mic output, one app final or explicit failure, and rejection of stale replies. See [stop before rearming](windows.md#stop-before-rearming) and [recovery tests](qualification.md#storage-and-recovery).

## What the evidence supports

I checked Git revisions and remote heads, compared 92 release files, verified all six weight references against upstream metadata, checked the base and CUDA package inventory, and cross-checked the playback figures against the saved measurements. The [evidence report](evidence.md) distinguishes historical results from proposed thresholds.

The first Windows trial must establish service-account access, session queries, job lifetime, task recovery, certificate trust and usable capture on this PC. The later trials must measure simultaneous recognition, speaker alignment, browser behavior, disk growth, fault recovery and endurance. The release decision remains with each project.
