# [M] One rule for which session's version gates a setting

## Goal

A setting that needs a newer harness is gated, and its upgrade advised, by
one rule for which recorded session shows the installed version. Every caller
uses that rule, so the gate and the upgrade advice never disagree, and a
project override never hides an upgrade.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ keep (rejected: drop).

Findings from the re-review, verified on main:

- [#247](https://github.com/kixel-ai/token-max/pull/247): `idle.rs` ~2168-2174
  passes `version::installed` only the requests in the setting owner's
  scope. So if the first session after an upgrade ran in a project with its
  own override, the home row still sees the old version and advises the
  upgrade, or calls the setting not applicable. Compute the versions from all
  of the group's requests, and use the owner filter only for eligibility.
- [#247](https://github.com/kixel-ai/token-max/pull/247):
  `Needs::advice` (`src/version.rs` ~183-192) checks each member's latest
  pinned (SDK) request across its whole history. The gate (`unmet` over
  `version::latest`) checks only the latest request of any client. So an old
  SDK request withholds the upgrade step even when upgrading the CLI would
  meet the gate, and a `replay.rs` test (~1056) locks that in. Settle this
  with the lower-confidence `version::latest` case in
  [the edges quest](/quest/m2/rereview-edges.md): `latest` keeps only each
  profile's newest request of any client, so an older SDK client goes
  unchecked. Pick one rule for both.

The same quest lists three window-only lookups: the compaction cap's
`unmeasured`, the subagent default card, and the MCP deny gate. Fix them
here if the rule settles them.
