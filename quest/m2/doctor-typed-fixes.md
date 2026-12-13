# [S] Replace string-parsed targets and setting owners in doctor

## Goal

Replace rendered-arrow string parsing (`doctor::target` splitting `" → "` / `" -> "`) and string-matched setting ownership (`doctor::names`) in `src/doctor.rs` with typed values, preserving byte-identical CLI output, edits, and exit codes.

Non-goals: changing `doctor` UX copy, recommendation logic, settings edit behavior, or CLI flags.

## Plan

- Carry the structured offered/target value on `Fix` (and `Recommendation` / section builders, replacing the string-derived `Joint.target` at `src/doctor.rs:144`) so neither `src/doctor.rs:169` (`target()`) nor `src/tui.rs:2991` (`target(&fix.value) == "1h"`) splits formatted `" → "` or `" -> "` display strings — preventing display copy or arrow-separator changes from silently breaking TTL/section grouping and TUI target checks.
- Replace string-based owner matching in `src/doctor.rs:940` (`names(owner, file, key)`) and its callers with a typed setting-owner representation (file + key or structured enum) threaded from `controls` / `report`, eliminating fragile substring checks against formatted `[file] key` strings.
- Keep all rendered text, interactive prompts, `--plain` output, and JSON/exit-code behavior byte-identical.
- **Verification:** update/add unit tests in `src/doctor.rs` covering unicode vs ASCII display formatting, grouped section summaries, and managed/user/project owner matching without string parsing, and verify existing `just check` and `cli` tests pass with unchanged output.
