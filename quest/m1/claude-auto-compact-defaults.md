# [M] Replay Claude Code's current automatic compaction windows

## Goal

`token-max doctor` uses the automatic compaction window the installed Claude
Code can apply when no explicit window is set. An uncertain rollout or
documented exception leaves the estimate uncertain and names the reason.

## Plan

- [Claude Code's model reference](https://code.claude.com/docs/en/model-config#default-auto-compact-thresholds)
  documents a native-1M default window of 400K (trigger near 367K) since
  2.1.334, previously 1M (near 967K). The
  [2.1.335 notes](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21335)
  describe a staged rollout. `src/controls.rs` still assumes 967K when it has
  no eligible observation. Keep an applicable observation first. Use
  `Needs::claude(1, 334).met(version)` and documented client/model evidence
  to select the applicable default. Older installs use the old default
  without an upgrade recommendation. Match an observation to the install and
  setting in effect so an older trigger cannot establish the new default.
  Handle scheduled or
  self-hosted sessions, resumed long contexts, large fixed prefixes and gateway
  rules as documented. When neither the recorded trigger nor known rollout
  conditions settle which regime applies, leave the baseline unknown and
  explain the gap.
- The same reference documents a 1M assumption for unknown IDs, and that
  `CLAUDE_CODE_MAX_CONTEXT_TOKENS` applies to bare unknown `claude-` IDs from
  2.1.324. Model the documented cap, declaration and `[1m]` precedence on the
  same path, preserving unknown context where the version or alias resolution
  can't be established. Preserve explicit window and percentage overrides.
- Cover the old and new defaults, a raised or unknown window, a recorded
  trigger overriding the default, and a custom model before and after 2.1.324
  with synthetic scans through `doctor`. Update the related reference and
  replay semantics, including the existing Auto-compact window card when the
  proposed 400K is already the applicable default. Rerun the demos if the
  confirmation changes.
- Decided 2026-12-09 (maintainer, /quest-run): ✅ keep (rejected: drop)
