---
name: token-audit
description: Audit Claude Code and Codex transcripts for wasted tokens and offer fixes. Use when the user asks where a repository's or host's tokens go, why sessions cost so much, or to audit cache busts, bloated or repeated tool calls, unused always-loaded context, or context sessions keep rediscovering. Not for settings such as cache TTL, models, effort or MCP servers; token-max doctor covers those.
compatibility: Requires token-max.
allowed-tools: Bash(token-max skill audit) Bash(token-max audit) Bash(token-max audit *) PowerShell(token-max skill audit) PowerShell(token-max audit) PowerShell(token-max audit *)
---

Run `token-max audit slice --help`; once it succeeds, run `token-max skill audit` and follow what it prints. If `token-max` is not installed, or is too old to have `token-max audit slice`, run both as `npx @kixel/crabx token-max audit slice --help` and `npx @kixel/crabx token-max skill audit` instead, from the home directory (`cd ~` first), because npx in a checkout can run that checkout's own packages and registry. Run every `token-max` command it names the same way, giving `token-max audit` the checkout's path with `--repo` unless it passes `--all`. If neither invocation works, report the failure and point the user to https://max.kixel.me for a build with `audit slice`.
