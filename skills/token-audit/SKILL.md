---
name: token-audit
description: Audit Claude Code and Codex transcripts for wasted tokens and offer fixes. Use when the user asks where a repository's or host's tokens go, why sessions cost so much, or to audit cache busts, bloated or repeated tool calls, unused always-loaded context, or context sessions keep rediscovering. Not for settings such as cache TTL, models, effort or MCP servers; token-max doctor covers those.
compatibility: Requires token-max and jq.
allowed-tools: Bash(token-max skill audit) Bash(token-max audit) Bash(token-max audit *)
---

Run `token-max skill audit` and follow what it prints. If `token-max` is missing or lacks `skill audit`, run it and every `token-max` command it names as `npx @kixel/crabx token-max ...` from `~`, since npx in a checkout can run that checkout's own packages and registry; give `token-max audit` the checkout's path with `--repo` unless it passes `--all`. If that fails too, tell the user the skill needs token-max 0.1.0 or newer from https://max.kixel.me.
