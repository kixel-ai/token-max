# [M] Separate OpenCode context sizes from billed model usage

## Goal

For OpenCode 2.4.4 and newer, `token-max` uses context-sized counts where a
replay needs window occupancy and only uses billed counts for API-priced
results. Where the billed counts cannot be recovered, it says so.

## Plan

- [OpenCode 2.4.4](https://github.com/anomalyco/opencode/releases/tag/v2.4.4)
  stores context-sized prompt counts in `session_message.data.tokens`, scaling
  or padding input and cache fields to reflect the final attempt. Anthropic
  fallback and Google Interactions can have different context and billed
  counts. Its stored `cost` uses billed usage or the provider's reported
  charge. See [the final storage change](https://github.com/anomalyco/opencode/pull/67833)
  and [the earlier attribution change](https://github.com/anomalyco/opencode/pull/67758).
  `src/opencode.rs` currently uses the message counts as measured billing
  input, which can misprice a step before any replay starts.
- Trace writer-version evidence and persisted usage in the tagged source and
  synthetic databases. Use authoritative billed tokens when available. When a
  supported route can rewrite the counts and there's no billed breakdown or
  proof the fields coincide, leave billed input unpriced. Do not substitute
  OpenCode's `cost` for a `models.dev` API-price counterfactual. A session's
  creation version does not establish the writer of a step in a resumed
  history. Keep the 2.4.3 and v1 behavior where the billing semantics are known.
- Exercise the normal `sessions` and `doctor` paths with a known billed
  request, a rewritten request, and mixed histories. Update replay semantics
  and carry context-sized evidence into any later compaction replay.
- Decided 2026-12-09 (maintainer, /quest-run): ✅ keep (rejected: drop)

## Related

- [OpenCode compaction and warming](/quest/m1/harnesses/opencode-replays.md) - depends on accurate OpenCode usage evidence
