# [M] Share the OpenCode, Antigravity and T3 readers' plumbing

## Goal

OpenCode and Antigravity read their stores through the same helpers as T3 and
the other harnesses, with no copied mechanism. A harness added next writes
only what differs about it. Keep doctor output unchanged.

## Plan

- Share read-only no-mutex SQLite snapshots, busy timeouts, optional length
  limits, query-only mode, untrusted schema, defensive mode and rollback.
  Bound Antigravity values and require a real conversation_summaries table.
  Share safe native errors. Keep T3's 32 MiB cache in its callback and retain
  schema, budget and access failures without exposing SQLite text. Native
  usage survives unavailable T3 metadata.
- Share empty profile fields with explicit TTL and compaction inputs. Preserve
  OpenCode's Anthropic lifetime and Antigravity's compaction controls.
- Represent missing and unsupported T3 instances as alternatives. Keep shared
  root resolution, Antigravity aliases and symlink ownership.
- Preserve live settings readers and Antigravity's transcript line rules.
- Share OpenCode's environment or home resolution, reuse subagent modification
  times and charge ordinary input through the standard price helper.
- Track project switches separately in [OpenCode defaults](/quest/m2/opencode-project-defaults.md).

## Related

- [OpenCode replays](/quest/parked/opencode-replays.md) - will reuse the shared OpenCode profile constructor once unparked
