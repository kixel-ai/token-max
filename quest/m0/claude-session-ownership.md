# [M] Make Claude session ownership deterministic and mark incremental exports

## Goal

Charge each Claude Code API request once to its originating session deterministically across resumed and forked transcripts in `token-max sessions`, and expose minimal lineage and incremental-accounting metadata so downstream consumers (`kixel-ai/quest`) never double-count already-uploaded prefixes.

Non-goals: Antigravity (`agy`) — downstream [kixel-ai/quest#2258](https://github.com/kixel-ai/quest/pull/2258) found 0/94 same-start Antigravity pairs shared a PR, so Antigravity is excluded; changing Codex's existing `forked_from_id` ownership rules; editing local JSONL transcripts.

## Plan

Decided 2026-12-20 (maintainer, `/quest-import`): ✅ Plan (Claude only): capture a failing resume/fork fixture, make Claude request ownership deterministic, and expose minimal lineage/accounting evidence so resumed prefixes aren't double-counted (rejected: small co-resident-only fix leaving absent-original dedup to Quest; closing as unready; Antigravity scope).

Verified root cause (codebase + read-only metadata inspection of Claude Code transcripts):
- Claude Code's resumed and forked transcripts rewrite top-level `sessionId` on every copied record (`assistant`, `user`, `attachment`, `system`) to the fork's UUID while attaching `"forkedFrom": {"sessionId": "<immediate-source>", "messageUuid": "<uuid>"}`. Newly generated records in the fork omit `forkedFrom`. In chained forks (`root -> fork1 -> fork2`), every copied record in `fork2` names its immediate source (`fork1`).
- `src/reader.rs` currently ignores `forkedFrom`; `reader::add` deduplicates requests globally by `message.id`/`requestId`/`requestRef`, appends `locations`, and keeps `previous.session` from whichever file sorted first.
- `src/sessions.rs` (`Owners::of` and `Owners::holding`) immediately returns `&r.session` for non-Codex harnesses, so a Claude fork whose filename sorts before its source steals ownership of the source's requests.
- `src/window.rs` (`CLAUDE` schema) omits `forkedFrom.sessionId`, so filtered `--session` and `--since` scans can miss source transcripts that bridge lineage across files.

Implementation steps:
1. **Add sanitized synthetic regression fixtures (`src/sessions.rs`):** Capture failing cases before fixing (never real transcripts or prompt/reply text):
   - Rewritten-ownership fork (`a-fork.jsonl` sorting before `b-source.jsonl`) where copied assistant records carry the fork's `sessionId` and `"forkedFrom": {"sessionId": "b-source", "messageUuid": "..."}`, asserting the source owns the copied requests and the fork owns only its post-fork requests (with `start` reflecting its first owned request).
   - Chained forks (`root -> fork1 -> fork2`) in reversed filename order, asserting identical output under full history and filtered `--since` / `--session` reads (`window_agrees`).
   - Absent original (`fork.jsonl` whose `forkedFrom.sessionId` points to a source file not on disk), asserting unique post-fork work is preserved without double-counting the copied prefix per the settled `## Waiting` policy.
   - Independent Claude sessions sharing an identical start timestamp (no shared `message.id` and no `forkedFrom`), asserting both sessions retain 100% of their spend.
   - Preserve the existing legacy copy fixture (`claude_subagents_and_copies_are_their_own_sessions_and_count_once`) where copied records retain the original `sessionId` without `forkedFrom`.
2. **Capture `forkedFrom` and make Claude ownership deterministic (`src/window.rs`, `src/reader.rs`, `src/sessions.rs`):**
   - Add `("forkedFrom", Node::Object(&[("sessionId", Node::Id)]))` to `CLAUDE` in `src/window.rs` (and unit-test it in `window::tests`) so `--since` and `--session` filtered reads pull in fork source transcripts deterministically.
   - Parse `forkedFrom.sessionId` in `src/reader.rs` and `sessions::Names::Claude`, storing session-level `forked_from` on `sessions::Facts` and retaining per-request copy vs original provenance across `reader::add` merges so file discovery order never alters ownership.
   - Extend `Owners::of` and `Owners::holding` in `src/sessions.rs` for Claude: a non-`forkedFrom` occurrence always outranks a `forkedFrom` copy; among multiple copies (or legacy rewritten copies lacking `forkedFrom`), rank deterministically by lineage depth (following `forked_from` edges, bounded against cycles) and earliest creation timestamp / session ID rather than read order. Keep `Scan.requests` globally deduplicated so `doctor` and `report` host spend totals remain unchanged.
3. **Expose additive lineage and incremental-accounting metadata (`src/sessions.rs`, `docs/reference.md`, `docs/semantics.md`):**
   - Implement the `## Waiting` decision on `sessions::Session` (recommended: additive `forkedFrom` omitted when `None`, populated from Claude's `forkedFrom.sessionId` and Codex's `forked_from_id`, plus an explicit `accounting: "incremental"` marker so `kixel-ai/quest` ClickHouse views can gate legacy duplicate-start collapsing without hardcoding `catalogRevision` digests).
   - Document deterministic Claude fork ownership, absent-original handling, and the new additive fields in `docs/reference.md` (`## Session export`) and `docs/semantics.md`.

## Waiting

- Maintainer: When a Claude fork transcript's `forkedFrom.sessionId` points to a source transcript that is absent from disk, how should `token-max sessions` attribute the copied `forkedFrom` requests and what additive JSON fields should `Session` expose for downstream replay ([kixel-ai/quest#2258](https://github.com/kixel-ai/quest/pull/2258))? (Real Claude forks stamp `"forkedFrom": {"sessionId": "<immediate-source>", "messageUuid": "..."}` on every copied record; in a 3-deep chain `root -> fork1 -> fork2`, `fork2`'s copies all name immediate `fork1`, so synthesizing an absent `fork1` row from `fork2.jsonl` would combine `root + fork1` and overwrite an already-uploaded incremental `fork1`.)
  - Exclude absent-source forkedFrom copies from the fork's totals; add `forkedFrom` and `accounting: "incremental"` (Recommended) - Each fork's `models`/`costUsd` always contain only its own non-`forkedFrom` requests (invariant whether the source file is present, rotated/deleted, or filtered via `--session`), preventing double-counting and chained-fork corruption; adds `forkedFrom` (omitted when null, populated for Claude and Codex) and `accounting: "incremental"` on `Session`. Trade-off: if a source file was deleted before any export ever ran, its spend is omitted from `sessions` (host-wide `doctor` totals still count `Scan.requests`).
  - Exclude from fork totals and add an `inherited` absent-source summary alongside `forkedFrom` and `accounting: "incremental"` - Keeps `models`/`costUsd` strictly incremental while exposing an optional `inherited` count/cost summary when copied requests lacked a local source file, letting consumers distinguish a never-uploaded deleted source from an already-uploaded one. Trade-off: wider wire schema and extra repricing path for omitted copies.
  - Charge absent-source copies to the fork and expose `forkedFrom` plus copied-prefix totals for consumer subtraction - Preserves never-exported deleted-source spend in the fork's `costUsd`, requiring Quest to subtract copied totals when the source is already stored. Trade-off: fork `costUsd` and `models` change depending on whether the source file still sits on disk, breaking filtered/post-rotation invariance and pushing model-level subtraction into Quest.

## Closes

- [#496](https://github.com/kixel-ai/token-max/issues/496)

## Related

- [kixel-ai/quest#2258](https://github.com/kixel-ai/quest/pull/2258) - downstream Quest deduplication waiting on deterministic Claude ownership and incremental accounting metadata
