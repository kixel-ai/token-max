# [XS] Include OpenCode and Antigravity in top-level docs

## Goal

Update the top-level framing in `README.md`, `AGENTS.md`, and `quest/README.md`
so they consistently include OpenCode and Antigravity alongside Claude Code and
Codex, closing out the OpenCode and Antigravity support epic now that both
harnesses have shipped (`v0.1.0` through `v0.1.2`).

## Plan

Decided 2026-12-10 (maintainer, /quest-plan backlog audit): ✅ move the two
indefinitely parked follow-ups ([OpenCode compaction and warming](/quest/parked/opencode-replays.md)
and [Antigravity plugin extensions](/quest/parked/antigravity-plugin-extensions.md))
to `quest/parked/` and close out the top-level doc framing now (rejected: hold
top-level doc updates behind parked quests indefinitely).

- Update the opening framing in `README.md` (lines 8 and 52; line 110 and
  `Cargo.toml` already list all four harnesses), `AGENTS.md` (line 3), and
  `quest/README.md` (line 5) to name Claude Code, Codex, OpenCode, and
  Antigravity accurately without overclaiming checks each harness lacks.
- Verify links and formatting with `just check`.

## Related

- [Release check](/quest/recurring/releases.md) - reads OpenCode's and agy's
  releases for new settings
- [OpenCode compaction and warming](/quest/parked/opencode-replays.md) - parked
  follow-up for remaining OpenCode replays
- [Antigravity plugin extensions](/quest/parked/antigravity-plugin-extensions.md) - parked
  follow-up for Agent Plugins `extensions["com.google.antigravity"]`
