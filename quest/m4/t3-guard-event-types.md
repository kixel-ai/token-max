# [S] Classify T3 V2 event types added since c4ce7b0

## Goal

Classify the four persisted T3 V2 `orchestration_events` types added upstream since `c4ce7b0` (`thread.issue-synced`, `thread.tool-overrides-updated`, `thread.visit-recorded`, `run.output-submitted`) in `src/t3/guards.rs` so idle-timer guards stay known on threads where the `c4ce7b0` and newer `IdleCompaction.ts` predicates agree, while keeping guards unknown whenever the two predicates can disagree or an event type is unrecognized, and without misrepresenting `IdleCompaction.ts` predicate parity in `src/t3.rs::SOURCE` or `docs/t3.md`.

## Plan

- **Caused by:** Upstream `pingdotgg/t3code` added persisted V2 event types after `c4ce7b0fd74f6beb37ed6034f5c8416e5aa7e165` (`src/t3.rs:22`); no single `token-max` PR caused this.
- **Event classification (`src/t3/guards.rs:29-78`):**
  - Verify each event's exact upstream schema and payload semantics in `pingdotgg/t3code` before finalizing.
  - Add `thread.issue-synced` and `thread.tool-overrides-updated` to `THREAD` (whole-thread snapshots).
  - Add `thread.visit-recorded` (partial read-state update via `applyOrchestrationV2ThreadVisit`, not a whole-thread snapshot) and `run.output-submitted` (updates only `$.output`) to `IGNORED`.
  - Do not add `thread.patched`: it is a WebSocket `ShellStream` delta rather than a persisted `orchestration_events` row.
  - Keep `classify` (`src/t3/guards.rs:401-409`) returning `None` and `Log` setting `self.unsupported = true` (`src/t3/guards.rs:759`, `:1045`) for any unrecognized event type.
- **Guard soundness across `IdleCompaction.ts` drift:**
  - Upstream `apps/server/src/orchestration-v2/IdleCompaction.ts` drifted between `c4ce7b0` and newer T3 revisions (`runOutcome(latestRun) !== "completed"`, filtering out `app_owned` subagents, and `blocksIdleCompaction` gating only `background_task` plus `claude-session-cron:` commands).
  - Never report a guard as known when `c4ce7b0` and newer `IdleCompaction.ts` predicates can disagree: when a gap involves a condition affected by that drift (such as `subagent`, `command_execution`, or `dynamic_tool` items or `runOutcome` differences) on a database with post-`c4ce7b0` events (or without a known predicate version), keep that guard explicitly unknown instead of reporting the old `c4ce7b0` predicate as measured fact.
  - File a verified out-of-scope follow-up GitHub issue to audit full `IdleCompaction.ts` predicate parity and re-pin `SOURCE`.
- **Pinning and documentation (`src/t3.rs`, `src/t3/guards.rs`, `docs/t3.md`):**
  - Keep `src/t3.rs::SOURCE` and `docs/t3.md`'s idle-predicate links pinned at `c4ce7b0fd74f6beb37ed6034f5c8416e5aa7e165` so predicate parity is not misrepresented. Cite per-event upstream commit references for the four newly classified event types in `src/t3/guards.rs` and `docs/t3.md`.
  - Reword `docs/t3.md:276-278` (which currently says any event type "the pinned revision does not define" leaves guards unknown) and the `IGNORED` doc comment at `src/t3/guards.rs:67` ("The pinned revision's other event types") so both accurately cover the post-pin classified event types and the predicate-drift unknown guard.
- **Tests:**
  - Add synthetic retained-event regression tests covering all four newly classified event types (whole-thread updates, ignored partial/output updates, pruning boundaries, and unrelated thread events) proving guards stay known when predicates agree.
  - Add a regression test with a post-`c4ce7b0` event plus an `app_owned` subagent / background item proving the guard stays unknown where `IdleCompaction.ts` drifted, and assert that a genuinely unknown event type still sets `unsupported` and never infers timer eligibility.

## Role

- code

## Closes

- [#523](https://github.com/kixel-ai/token-max/issues/523) - T3 idle-timer guards go unknown on event types added since the pinned revision
