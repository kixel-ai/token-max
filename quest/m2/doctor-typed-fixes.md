# [L] Replace string-matched setting owners with a typed owner

## Goal

Replace string-matched setting ownership in `src/doctor.rs` (`names(owner, file, key)`, and `manual`'s parsing of the same owner text) with a typed owner, preserving byte-identical CLI output, edits, and exit codes.

Non-goals: changing `doctor` UX copy, recommendation logic, settings edit behavior, or CLI flags.

## Plan

- Start after [Codex new thread and plan effort](/quest/m1/codex-new-thread-and-plan-effort.md) merges: it also edits the effort owners and `src/doctor.rs`.
- `names` and `owned` match the owner text of every check line (`CheckBase.owner` for cache TTL, compaction, turn-end, idle, speed, memory, background and the rest) and of the Bash cap, retention, advisor, main-session and subagent effort controls, so the typed owner replaces the `String` owner on those controls, on `CheckBase`, and on `controls::ScopedEnvironment::owners`, rendering through `Display` to today's text.
- Owner shapes to cover: `{file}:{key}`, the same with a note (` (default)`, ` (invalid; default)`, `effort::MODEL_DEFAULT`, `effort::NULL_MODEL`, `(recorded on …)`), a bare settings file, an environment variable, a T3 setting, and `effort::RECORDED`; `effort::recorded`, `defaults.rs`'s `MODEL_DEFAULT` suffix check, `report::retention_item`'s ` (default)` strip, and the window owner rewrites in `controls.rs` then match the type instead of text.
- Keep all rendered text, interactive prompts, `--plain` output, and JSON/exit-code behavior byte-identical.
- **Verification:** unit tests covering managed/user/project/environment/T3 owner matching without string parsing, and the existing `just check` and `cli` tests passing with unchanged output.

## Required

- [Codex new thread and plan effort](/quest/m1/codex-new-thread-and-plan-effort.md) - also edits the effort owners and `src/doctor.rs`, so this retypes them after it lands
