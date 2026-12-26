# [M] Read OpenCode's managed config

## Goal

Every OpenCode line honors the machine's managed config, which outranks every
other OpenCode config: a switch or cache lifetime it sets is what the line
shows, and token-max offers no edit that it would override. Managed config
token-max can't read is named, and the lines it could change stay unresolved.

## Plan

`layers` in `src/opencode.rs` reads the global files and `OPENCODE_CONFIG`.
`project_files` adds a session's project files, and `CacheStack::with` puts those
and `OPENCODE_CONFIG_CONTENT` on top. Managed config must go above all of them,
so appending it to `layers` would rank it too low. OpenCode 2.6.7's `config.ts` and
`config/discovery.ts` load managed settings after all of those, lowest first:

1. The system directory's `opencode.json` and `opencode.jsonc`: `/etc/opencode`,
   `/Library/Application Support/opencode`, or `ProgramData\opencode` on the
   drive Windows runs from (not `%ProgramData%`).
2. macOS managed preferences, `ai.opencode.managed.plist` under
   `/Library/Managed Preferences/<user>/`, else directly under it.
3. Since 2.6.0, the `Config` value of `HKLM\SOFTWARE\Policies\opencode`.

Decided 2026-12-26 (afk, /quest-afk): ✅ notice OpenCode's macOS profile / Windows Group Policy managed config and leave affected settings unresolved (rejected: read both via plutil/registry; read only system directory files and document the gap).

- Read the system directory's files above every other layer, for the cache TTL line,
  the MCP server and skill switches and the subagent model lines. A setting
  they decide gets no edit and names the file as its owner.
- For the plist, follow what `src/discovery.rs` does for Claude Code's
  (`managed_preferences`): notice the file exists, say token-max doesn't read it,
  and leave the settings it could change unresolved.
- That pattern sees only files, so the registry policy needs its own check on
  Windows: ask whether the key's `Config` value exists, and treat it as the plist
  when it does.
- Keep managed config under `--defaults`, as for Claude Code and Codex, since a
  user can't change it. `default_state` in `src/context.rs` returns early for a
  project file's switch "since OpenCode has none" (a policy), which stops being
  true. Test a server that managed config and a project file both turn off.
- Read `policies` too: an `mcp.use` or `skill.use` entry, or the older
  `integration.use` with an `mcp:` or `skill:` resource, can turn a server or
  skill off. Unlike settings, the earliest-loaded policy wins, and OpenCode
  loads managed ones first.
- Take the directory from `DiscoveryOptions` so tests use a synthetic one, and
  read it over `--ssh` too.

Out of scope, and worth a sentence in `docs/reference.md`: the OpenCode Console
workspace config 2.6.0 applies below user config is held only in OpenCode's
memory, so token-max can't see it. The per-project overlay under
`~/.config/opencode/project/` is an experiment that is off in releases.

## Role

- code

## Related

- [Replay OpenCode compaction and warming](/quest/parked/opencode-replays.md) - its settings need the same layers
