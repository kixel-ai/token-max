# [M] Read Claude Code's Windows registry policy for effort locks and model allowlists

## Goal

On Windows, `token-max` reads Claude Code's Windows registry policy under
`SOFTWARE\Policies\ClaudeCode` during discovery and applies its
`lockedEffortLevel` and model allowlist (`availableModels`) with Claude Code's
exact managed-source precedence, so `Main-session effort`, `Main-session
default`, and model-allowlist cards report the registry owner and withhold user
edits the registry overrides. Non-goals: reading non-Windows MDM profiles or
changing non-Windows managed-settings precedence.

## Plan

- Decided in
  [kixel-ai/token-max#424](https://github.com/kixel-ai/token-max/pull/424#issuecomment-7543232830):
  ✅ keep Windows registry policy reading separate from #424 and read it via
  `reg query` on Windows (rejected: leaving every Windows effort line unknown on
  Claude Code 2.1.340+; implementing registry reading inside #424).
- Verify exact managed-source precedence and merge behavior against the minimum
  supported Windows Claude Code binary (`2.1.340+`) before encoding it:
  Anthropic's managed-settings reference documents remote -> HKLM -> merged
  managed files -> HKCU (with HKCU as fallback when no higher admin policy is
  present, plus default first-wins vs. explicit merge mode), rather than both
  registry hives unconditionally outranking the managed file.
- On Windows (`#[cfg(windows)]`), read the documented JSON `Settings` value from
  `HKLM\SOFTWARE\Policies\ClaudeCode` and `HKCU\SOFTWARE\Policies\ClaudeCode`
  via `reg query` during discovery (`src/discovery.rs`). Resolve the effective
  managed policy once in discovery for every managed-settings reader (not only
  `lockedEffortLevel` and `availableModels`, so other managed-file checks never
  report a conflicting managed-file owner that HKLM overrode in first-wins
  mode), and track the owning source per setting when merge mode applies (so an
  HKLM `lockedEffortLevel` combined with a managed-file `availableModels` keeps
  both effective controls and their owners). Distinguish an absent registry
  key/value (no policy) from a `reg query` execution failure or
  unreadable/malformed JSON document: when the winning source cannot be
  determined, leave the effective control unresolved and do not offer an edit,
  preserving #424's handling of an invalid lock.
- Exercise synthetic fixtures covering HKLM vs. managed file (both first-wins
  and merge mode, including per-setting ownership across HKLM and managed file),
  managed file vs. HKCU, HKLM vs. HKCU, policy containing unrelated keys,
  unreadable/malformed registry JSON, and absent keys, and verify on a Windows
  host over SSH or directly on a Windows host. Update `docs/semantics.md` and
  `docs/reference.md` to remove the documented Windows registry gap, and run
  `just check`.

**Verification so far**

Windows Claude Code 2.1.340 returned the temporary HKCU `availableModels`
list in the SDK's `get_settings` response, but omitted `lockedEffortLevel`.
With `CLAUDE_CODE_EFFORT_LEVEL=high`, Opus requests to a loopback stub kept
`output_config.effort` at `high` for HKCU locks of both `low` and `medium`.
Do not infer that HKCU can lock effort from its ability to limit models.

## Waiting

- Maintainer (PC): Provide a disposable Windows environment where machine
  policy can be set for Claude Code 2.1.340. Verify HKLM against a conflicting
  managed file in first-wins and merge modes, including an HKLM effort lock
  with a file-only model list, and verify that either admin source excludes
  HKCU. Check the SDK's effective settings and the effort sent to a local
  stub API. The shared Windows host must keep its real policy unchanged.

## Hosts

- windows - needs Windows `reg query` and Windows Claude Code to verify registry policy behavior

## Closes

- [#430](https://github.com/kixel-ai/token-max/issues/430)

## Related

- [kixel-ai/token-max#424](https://github.com/kixel-ai/token-max/pull/424) - introduces `lockedEffortLevel` resolution and owner reporting that Windows registry policy plugs into
