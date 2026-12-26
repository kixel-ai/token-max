# [S] Classify T3 V2 event types added since c4ce7b0

## Goal

Classify the four persisted T3 V2 `orchestration_events` types added upstream since `c4ce7b0` (`thread.issue-synced`, `thread.tool-overrides-updated`, `thread.visit-recorded`, `run.output-submitted`) in `src/t3/guards.rs` so idle-timer guards stay known instead of degrading to `unsupported`, while keeping fail-loud `unsupported` behavior for genuinely unknown event types and without misrepresenting `IdleCompaction.ts` predicate parity in `src/t3.rs::SOURCE` or `docs/t3.md`.

## Plan

- **Caused by:** Upstream `pingdotgg/t3code` added persisted V2 event types after `c4ce7b0fd74f6beb37ed6034f5c8416e5aa7e165` (`src/t3.rs:22`); no single `token-max` PR caused this.
- **Event classification (`src/t3/guards.rs:29-78`):**
  - Verify each event's exact upstream schema and payload semantics in `pingdotgg/t3code` before finalizing.
  - Add `thread.issue-synced` and `thread.tool-overrides-updated` to `THREAD` (whole-thread snapshots).
  - Add `thread.visit-recorded` (partial read-state update via `applyOrchestrationV2ThreadVisit`, not a whole-thread snapshot) and `run.output-submitted` (updates only `$.output`) to `IGNORED`.
  - Do not add `thread.patched`: it is a WebSocket `ShellStream` delta rather than a persisted `orchestration_events` row.
  - Keep `classify` (`src/t3/guards.rs:407-415`) returning `None` and `Log` setting `self.unsupported = true` (`src/t3/guards.rs:759`, `:1045`) for any unrecognized event type.
- **Pinning and documentation (`src/t3.rs`, `docs/t3.md`):**
  - Upstream `apps/server/src/orchestration-v2/IdleCompaction.ts` also drifted between `c4ce7b0` and newer T3 revisions (`runOutcome(latestRun) !== "completed"`, filtering out `app_owned` subagents, and `blocksIdleCompaction` gating only `background_task` plus `claude-session-cron:` commands).
  - Keep `src/t3.rs::SOURCE` and `docs/t3.md`'s idle-predicate links pinned at `c4ce7b0fd74f6beb37ed6034f5c8416e5aa7e165` so predicate parity is not misrepresented. Cite per-event upstream commit references for the four newly classified event types in `src/t3/guards.rs` and `docs/t3.md`.
  - File a verified out-of-scope follow-up GitHub issue to audit `IdleCompaction.ts` drift and re-pin `SOURCE`.
- **Tests:**
  - Add synthetic retained-event regression tests covering all four newly classified event types (whole-thread updates, ignored partial/output updates, pruning boundaries, and unrelated thread events) proving guards stay known and accurate.
  - Assert that a genuinely unknown event type still sets `unsupported` and never infers timer eligibility.

## Role

- code

## Closes

- [#523](https://github.com/kixel-ai/token-max/issues/523) - T3 idle-timer guards go unknown on event types added since the pinned revision
