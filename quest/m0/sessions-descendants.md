# [M] Export descendant session trees with sessions --session --descendants

## Goal

Add an opt-in `--descendants` flag (requiring `--session`) to `token-max sessions` (locally and over `--ssh`) that emits the selected sessions plus their transitive `parent`-linked descendant trees (subagents and Codex review threads) without scanning unrelated sessions, unblocking targeted session export in `kixel-ai/quest` without silently dropping subagent spend.

Non-goals: changing unfiltered `sessions` output, changing `doctor`, `vibes`, or `audit`, traversing Codex `forked_from` links as descendants, or building a separate incremental billing reader before re-measuring targeted `sessions`.

## Plan

- Decided 2026-12-12 (maintainer, `/quest-plan`): ✅ expose descendant inclusion via an opt-in `--descendants` flag requiring `--session` (rejected: including descendants by default whenever `--session` is passed).
- Decided 2026-12-12 (maintainer, `/quest-plan`): ✅ traverse transitive `parent` links only — Claude subagents, Codex thread-spawn subagents and review threads, and OpenCode/Antigravity child sessions (rejected: also traversing Codex `forked_from` links, since a user fork is an independent sibling session rather than subagent spend owned by the parent; `window::reads()` still reads forks in the join graph for request deduplication).
- Context: [kixel-ai/token-max#450](https://github.com/kixel-ai/token-max/pull/450) landed `--session <id>` matching exact native IDs in `sessions::export()` (`src/sessions.rs:493-498`), whereas downstream `kixel-ai/quest` ([kixel-ai/quest#1713](https://github.com/kixel-ai/quest/issues/1713)) relies on receiving the selected session's subagent tree so `send.ts` can walk `s.parent`.
- **CLI and SSH plumbing (`src/cli.rs`, `src/ssh.rs`, `src/wire.rs`):**
  - Add `--descendants` to `Options::Sessions`, failing loudly if `--descendants` is given without at least one `--session`.
  - Allow `--descendants` in the `--ssh-scan` path for `Options::Sessions`, forward it through `Scope::Sessions` and `Job::Sessions`, and carry it into `ScanOptions` and `sessions::Options`.
- **Transcript reading (`src/reader.rs`, `src/antigravity.rs`, `src/window.rs`):**
  - Claude Code and Codex already pull transitive parent/child transcripts through `window::reads()` (`src/window.rs:506-551` hashes `sessionId`, `agentId`, `parent_thread_id`, and `payload.source.subagent.thread_spawn.parent_thread_id` into `joins`), and OpenCode reads all sessions in its database with `parent` populated.
  - Antigravity currently pre-filters conversation files strictly to `wanted` IDs in `Reader::antigravity()` (`src/reader.rs:1661-1677`). When `descendants` is true, close `wanted` transitively over `conversation_summaries.parent_conversation_id` (via `antigravity::summaries`) before filtering files so Antigravity subagent transcripts are not skipped before reading.
- **Export filtering (`src/sessions.rs`):**
  - In `sessions::export()`, when `options.descendants` is true and `options.sessions` is set, compute the transitive closure of session keys reachable from the exact matched native IDs via `Facts.parent` (scoped to `options.harnesses`, bounded against parent cycles), and emit rows for any session key in that closure. When `--limit` is also passed with `--descendants`, apply `--limit` to the matched root sessions (newest by start) before expanding their descendants so a selected session's subagent tree is never half-truncated.
  - Keep exact ID matching when `options.descendants` is false, and keep `Owners::of` fork deduplication unchanged so a Codex fork joined for deduplication is never emitted as a descendant.
- **Verification:** add synthetic tests (local and `--ssh`) covering `--descendants` without `--session` failing loudly, multi-level nested Claude subagents (including `agent-*.jsonl` fallback IDs), Codex nested `thread_spawn` and review threads, Codex `forked_from` NOT emitted as a descendant while still deduplicating copied requests, OpenCode and Antigravity multi-level subagent trees, `--descendants` combined with `--since` and `--harness`, and identical totals vs. an unfiltered scan. Update `docs/reference.md` and run `just check`.
