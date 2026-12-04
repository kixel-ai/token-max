# [XS] Accept a null tools map in Codex world_state deltas

## Goal

A Codex `world_state` delta whose `tools` or `top_level_tools` map is `null`
no longer aborts the scan with `invalid context object`, so `token-max
sessions` exports that session and every other session.

## Plan

Decided 2026-12-03 (maintainer, /quest-import): ✅ plan in `m1` (rejected:
`m0`, since it isn't a token-max regression and holding releases wouldn't get
the fix out any sooner; close).

`Observer::world_state` in `src/exposure.rs` runs `record` on each present
`tools`/`top_level_tools` value, and `record` rejects `null`. The sibling
fields (`host_skills`, `agents_md`, `managed_developer_instructions`) already
read a `null` value as "clear this category". Give the two maps the same
handling (clear `McpDiscovery`/`McpSchema`), and keep rejecting other
non-object values. Before choosing, check Codex's delta semantics in its
source: a null map might mean "unset" rather than "empty". Add a synthetic
regression for:

```json
{"type":"world_state","timestamp":"2026-11-01T00:00:00Z","payload":{"full":false,"state":{"tools":null}}}
```

beside `world_state_tracks_opaque_identities_and_compaction`, and document the
rule in `docs/semantics.md` where world_state is covered.

## Closes

- [#377](https://github.com/kixel-ai/token-max/issues/377)
