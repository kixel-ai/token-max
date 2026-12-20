# [M] Make Claude session ownership deterministic and mark incremental exports

## Goal

Charge each Claude Code API request once to its originating session deterministically across resumed and forked transcripts in `token-max sessions`, and expose minimal lineage and incremental-accounting metadata so downstream consumers (`kixel-ai/quest`) never double-count already-uploaded prefixes.

Non-goals: Antigravity (`agy`) — downstream [kixel-ai/quest#2258](https://github.com/kixel-ai/quest/pull/2258) found 0/94 same-start Antigravity pairs shared a PR, so Antigravity is excluded; changing Codex's existing `forked_from_id` ownership rules; editing local JSONL transcripts.

## Plan

Decided 2026-12-20 (maintainer, `/quest-import`): ✅ Plan (Claude only): capture a failing resume/fork fixture, make Claude request ownership deterministic, and expose minimal lineage/accounting evidence so resumed prefixes aren't double-counted (rejected: small co-resident-only fix leaving absent-original dedup to Quest; closing as unready; Antigravity scope).

Decided 2026-12-20 (maintainer, [PR #498](https://github.com/kixel-ai/token-max/pull/498#issuecomment-7889041514)): ✅ Exclude absent-source `forkedFrom` copies from the fork's totals; add `forkedFrom` (omitted when null, populated for Claude and Codex) and `accounting: "incremental"` on `Session` — keeps each fork's `models`/`costUsd` strictly incremental and invariant across co-resident, deleted-source, and `--session` reads without corrupting 3-deep fork chains (`root -> fork1 -> fork2`) (rejected: adding an `inherited` absent-source summary; charging absent-source copies to the fork with copied-prefix totals).

Verified root cause (codebase + read-only metadata inspection of Claude Code transcripts):
- Claude Code's resumed and forked transcripts rewrite top-level `sessionId` on every copied record (`assistant`, `user`, `attachment`, `system`) to the fork's UUID while attaching `"forkedFrom": {"sessionId": "<immediate-source>", "messageUuid": "<uuid>"}`. Newly generated records in the fork omit `forkedFrom`. In chained forks (`root -> fork1 -> fork2`), every copied record in `fork2` names its immediate source (`fork1`).
- `src/reader.rs` currently ignores `forkedFrom`; `reader::add` deduplicates requests globally by `message.id`/`requestId`/`requestRef`, appends `locations`, and keeps `previous.session` from whichever file sorted first.
- `src/sessions.rs` (`Owners::of` and `Owners::holding`) immediately returns `&r.session` for non-Codex harnesses, so a Claude fork whose filename sorts before its source steals ownership of the source's requests.
- `src/window.rs` (`CLAUDE` schema) omits `forkedFrom.sessionId`, so filtered `--session` and `--since` scans can miss source transcripts that bridge lineage across files.

Implementation steps:
1. **Add sanitized synthetic regression fixtures (`src/sessions.rs`):** Capture failing cases before fixing (never real transcripts or prompt/reply text):
   - Rewritten-ownership fork (`a-fork.jsonl` sorting before `b-source.jsonl`) where copied assistant records carry the fork's `sessionId` and `"forkedFrom": {"sessionId": "b-source", "messageUuid": "..."}`, asserting the source owns the copied requests and the fork owns only its post-fork requests (with `start` reflecting its first owned request).
   - Chained forks (`root -> fork1 -> fork2`) in reversed filename order, asserting identical output under full history and filtered `--since` / `--session` reads (`window_agrees`).
   - Absent original (`fork.jsonl` whose `forkedFrom.sessionId` points to a source file not on disk), asserting copied `forkedFrom` requests are excluded from the fork's `models`/`costUsd` totals while unique post-fork work is preserved (and host-wide `doctor` totals still count `Scan.requests`).
   - Independent Claude sessions sharing an identical start timestamp (no shared `message.id` and no `forkedFrom`), asserting both sessions retain 100% of their spend.
   - Preserve the existing legacy copy fixture (`claude_subagents_and_copies_are_their_own_sessions_and_count_once`) where copied records retain the original `sessionId` without `forkedFrom`.
2. **Capture `forkedFrom` and make Claude ownership deterministic (`src/window.rs`, `src/reader.rs`, `src/sessions.rs`):**
   - Add `("forkedFrom", Node::Object(&[("sessionId", Node::Id)]))` to `CLAUDE` in `src/window.rs` (and unit-test it in `window::tests`) so `--since` and `--session` filtered reads pull in fork source transcripts deterministically.
   - Parse `forkedFrom.sessionId` in `src/reader.rs` and `sessions::Names::Claude`, storing session-level `forked_from` on `sessions::Facts` and retaining per-request copy vs original provenance across `reader::add` merges so file discovery order never alters ownership.
   - Extend `Owners::of` and `Owners::holding` in `src/sessions.rs` for Claude: a non-`forkedFrom` occurrence always outranks a `forkedFrom` copy; when a request appears only as `forkedFrom` copies (source transcript absent from disk), exclude it from every fork's session totals rather than charging it to a fork or synthesizing an absent parent row; among multiple non-`forkedFrom` occurrences (such as legacy copies lacking `forkedFrom`), rank deterministically by lineage depth (following `forked_from` edges, bounded against cycles) and earliest creation timestamp / session ID rather than read order. Keep `Scan.requests` globally deduplicated so `doctor` and `report` host spend totals remain unchanged.
3. **Expose additive lineage and incremental-accounting metadata (`src/sessions.rs`, `docs/reference.md`, `docs/semantics.md`):**
   - Add `forkedFrom` (omitted when `None`, populated from Claude's `forkedFrom.sessionId` and Codex's `forked_from_id`) and `accounting: "incremental"` on `sessions::Session` so `kixel-ai/quest` ClickHouse views can gate legacy duplicate-start collapsing without hardcoding `catalogRevision` digests.
   - Document deterministic Claude fork ownership, absent-original handling, and the new additive fields in `docs/reference.md` (`## Session export`) and `docs/semantics.md`.

## Closes

- [#496](https://github.com/kixel-ai/token-max/issues/496)

## Related

- [kixel-ai/quest#2258](https://github.com/kixel-ai/quest/pull/2258) - downstream Quest deduplication waiting on deterministic Claude ownership and incremental accounting metadata
