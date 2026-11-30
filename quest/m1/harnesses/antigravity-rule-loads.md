# [S] Confirm how agy records a conditional rule's load

## Goal

Antigravity's rule-file lines count a `model_decision` rule's uses, and a
`glob` or `manual` rule's when a transcript records them, from what a real
`agy` conversation shows, and token-max's server, skill and rule lines match
`agy`'s own `/skills`, `/plugin` and `/context` listings on a maintainer host.

## Plan

[kixel-ai/token-max#327](https://github.com/kixel-ai/token-max/pull/327)
reads every source `agy` 1.5.17's `agy plugin validate` and built-in
customization guide name. It credits a `model_decision` rule with
`read_file` calls on its path, as the guide says such a rule loads like a
skill, and calls `glob` and `manual` rules' uses unrecorded. No conversation
on the maintainer's host has loaded a conditional rule yet.

- In a scratch workspace with one rule of each trigger, run a short `agy`
  conversation that should load each, and read only its transcript's step
  types, tool names and `read_file` paths. If a conditional load leaves a
  step or tool call of its own, count it; otherwise keep the lines as they
  are.
- Compare `doctor --details`' Antigravity lines with `/skills`, `/plugin` and
  `/context` in that session.
- `agy` 1.5.17's validator ignores `skills`, `agents`, `rules` and `hooks`
  under `extensions["com.google.antigravity"]` in an Agent Plugins
  `plugin.json`, and rejects the 1.1.0 `$schema`. Read them once a release's
  `agy plugin validate` accepts them. Decided 2026-11-29 (maintainer,
  /quest-run): ✅ defer until a shipped agy reads them (rejected: implement
  now; drop)

## Waiting

- Maintainer (PC): run the scratch conversation above on a host signed in to
  `agy`, since it spends quota and writes a conversation to `~/.gemini`;
  verify by its transcript's tool calls
