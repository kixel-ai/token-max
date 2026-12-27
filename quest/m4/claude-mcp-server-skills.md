# [M] Measure Claude Code MCP skill listing controls

## Goal

Measure whether Claude Code's `Skill(<server>:<skill>)`,
`Skill(mcp__<server>__*)` and `mcp__<server>` deny rules remove an MCP skill
from the model-visible listing. Offer a switch and saving only after that
behavior is established. Until then, keep Claude MCP skill rows standalone,
without a control, verdict or saving.

## Plan

- Keep the synthetic stdio MCP server probe isolated under `.tmp/` and record
  only protocol event names and counts.
- Repeat the probe in a signed-in interactive Claude Code session whose project
  settings load the server, then compare the Skills-extension listing under
  each deny rule.
- If a rule removes the listing, add only that measured control and saving to
  the replay, report and tests. If it does not, leave that rule withheld and
  document the evidence in `docs/semantics.md` and the reference.
- Keep classified skill calls and last-use timestamps in the supplying server's
  use evidence while keeping the skill's context cost standalone.

The signed-in Claude Code 2.1.358 `--print` probe established the
Skills-extension handshake but did not load MCP skills. An isolated interactive
profile stopped at first-run setup, so listing behavior remains unmeasured and
all Claude MCP skill controls and savings remain withheld.

## Waiting

- [x] Maintainer (PC): the signed-in probe was attempted with Claude Code 2.1.358.
  `--print` did not load MCP skills and the isolated interactive profile stopped
  at first-run setup, so no deny-rule listing effect was measured. Claude MCP
  skill controls and savings remain withheld.
