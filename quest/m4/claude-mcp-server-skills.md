# [M] Measure which Claude Code deny rules hide MCP skills

## Goal

Offer a Claude Code MCP skill switch and report savings only when the switch
removes the skill from the listing sent to the model. Explain when a rule
blocks calls but leaves the listing cost unchanged.

## Plan

The signed-in Claude Code 2.1.358 probe confirmed the synthetic server's
Skills-extension handshake. The `--print` run loaded no MCP skills and the
isolated interactive profile stopped at first-run setup. Until there is an
interactive measurement, keep each skill's listing cost separate and credit
its classified calls and last use to the server. Withhold skill switches,
verdicts and savings.

Compare a baseline with each documented `permissions.deny` rule on the same
synthetic server and skill. Test `Skill(docs:deploy)` for one skill,
`Skill(mcp__docs__*)` for the server's skills and `mcp__docs` for the whole
server. Check managed policy including `disableDirectMcpSkills`, which exempts
claude.ai connectors.

For proven switches, recognize existing user and managed denials, name
`Skill(...)` rules as skills in the defaults report and count overlapping
server and skill savings only once. Keep ambiguous plugin and added-directory
skills unswitchable. Update the reference and replay semantics with the results.

## Role

- code

## Waiting

- Maintainer (PC): repeat the synthetic server probe in a signed-in interactive
  Claude Code project. Record which rules remove the skill from the
  model-visible listing, keeping only protocol event names and counts.
