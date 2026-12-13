# [M] Cohort Claude compaction calibration at 2.1.341 and reflect 2.1.346 MCP spill

## Goal

Keep Claude Code compaction replay calibration and MCP output-cap reporting accurate after Claude Code 2.1.341 (direct compaction summaries without a draft pass) and 2.1.346 (saving background MCP tool results over 50,000 characters to a file, overridable via `anthropic/maxResultSizeChars`).

Non-goals: introducing unmeasured savings guesses, changing Codex or Antigravity compaction models, or changing `sessions` export output.

## Plan

- Decided 2026-12-12 (maintainer, `/quest-plan`): ✅ cohort Claude compaction summary calibration at `>= 2.1.341` (falling back to pre-2.1.341 samples with an explicit assumption when no `>= 2.1.341` samples exist) and update 2.1.346 background MCP disk-spill reporting and exposure attribution (rejected: updating docs/reporting only and deferring the 2.1.341 calibration cohort until a separate empirical audit).
- **Claude Code 2.1.341 compaction calibration (`src/compaction.rs`, `docs/semantics.md`):**
  - Claude Code 2.1.341 changed `/compact`, auto-compact, and `/rewind` to write summaries directly without an extra draft pass.
  - When a Claude profile's latest recorded session version (via `crate::version::installs` in `src/compaction.rs:2187`) is `>= 2.1.341`, prefer linked compaction summary samples recorded on `>= 2.1.341` so older pre-2.1.341 draft-pass compactions do not bias modeled summary token counts and costs.
  - When no `>= 2.1.341` compaction samples exist in the history, fall back to pre-2.1.341 samples and emit an explicit assumption stating that modeled summary costs came from pre-2.1.341 compactions before draft summaries were removed.
  - For profiles whose latest recorded session version is `< 2.1.341`, keep existing calibration behavior unchanged.
- **Claude Code 2.1.346 background MCP spill (`src/exposure.rs`, `src/report.rs`, `docs/semantics.md`):**
  - Claude Code 2.1.346 saves background MCP tool results over 50,000 characters to a file on disk (unless the tool raises `anthropic/maxResultSizeChars`).
  - Audit `src/exposure.rs` against synthetic Claude 2.1.346 transcripts where a background MCP tool spills its output to a file and a subsequent `Read` loads it: add attribution linking those spilled-file reads back to the originating MCP server/tool without keeping transcript text.
  - Update the MCP output-cap description in `src/report.rs:4841-4855` and `docs/semantics.md:801-803` to reflect the 2.1.346 background MCP 50,000-character spill threshold alongside `MAX_MCP_OUTPUT_TOKENS`.
- **Verification:** add synthetic tests covering (1) mixed `< 2.1.341` and `>= 2.1.341` compaction samples preferring `>= 2.1.341` on a `2.1.341+` install, (2) fallback to `< 2.1.341` samples emitting the explicit assumption, (3) `< 2.1.341` installs using pre-2.1.341 behavior, and (4) background MCP spilled-result exposure attribution and cap copy. Run `just check`.
