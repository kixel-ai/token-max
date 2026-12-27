# [M] Offer a switch for skills that come from Claude Code MCP servers

## Goal

A Claude Code skill an MCP server provides gets a `doctor` line that names the
server it comes from and the setting that turns it off, with the same cost,
use count and verdict as any other skill. A plugin's own skill keeps its line
without a switch.

## Plan

Claude Code 2.1.353 made skills from MCP servers generally available. They are
on by default for Pro, Max, Ultra and API key sign-ins, and
[turn on for Team and Enterprise](https://code.claude.com/docs/en/mcp#use-skills-from-mcp-servers)
on 2027-01-21.

- Their names are `<server>:<skill>`, with `claude_ai_<name>` for a claude.ai
  connector and `plugin_<plugin>_<server>` for a plugin's server. `skill` in
  `src/context.rs` treats any name with a `:` as a plugin's or an added
  directory's and offers no switch.
- The documented switches are `permissions.deny` rules: `Skill(<server>:<skill>)`
  for one skill, `Skill(mcp__<server>__*)` for all of a server's skills, and
  `mcp__<server>` for its skills and tools. The managed key
  `disableDirectMcpSkills` covers every server except claude.ai connectors.

First, with a synthetic MCP server on a current Claude Code, check whether each
deny rule removes the skill from the listing the model is sent or only blocks
the call. The docs say "block" and don't settle it. If the listing keeps the
entry, the rule saves nothing: offer no switch, and say on the line that the
server must be removed or denied to save its cost.

Then:

- Tell an MCP server's skill from a plugin's or a nested directory's
  (`apps/web:deploy`) by the servers the same session recorded, never by the
  name's shape alone. An ambiguous name keeps today's line.
- Count both the model's calls and typed uses, since a deny rule also blocks
  typed commands, unlike `skillOverrides`.
- Treat a denied skill as off, whether by its own rule, its server's skill rule
  or its server's rule, including from managed settings, and by
  `disableDirectMcpSkills` for every server but a claude.ai connector.
- Name `Skill(...)` deny rules as skills in `switch_name` and `switch_kind`
  (`src/defaults.rs`), which today would list one as a tool.
- Turning a server off on its own line also turns off its skills, so the walk
  must not count the skills' savings twice. OpenCode's server switch has the same
  overlap: fix both.
- Correct the sentence in `docs/semantics.md` that says other namespaced skills
  come only from a plugin or an added directory, and update `docs/reference.md`.

OpenCode 2.6.0 names MCP skills the same way, and its deny rule already takes the
whole ID. Beyond the overlap above it needs only a regression test.

The signed-in Claude Code 2.1.358 `--print` probe established the
Skills-extension handshake but did not load MCP skills. An isolated interactive
profile stopped at first-run setup. The replay now records the skill's cost
and credits observed uses to the supplying server. The listing effect of deny
rules remains unmeasured, so Claude skill switches and savings remain open.

## Role

- code

## Waiting

- Maintainer (PC): repeat the synthetic server probe in a signed-in interactive
  Claude Code project. Record which of the three deny rules above remove the
  skill from the model-visible listing, keeping only protocol event names and
  counts. Use that evidence to finish the controls and verdicts in the plan.
