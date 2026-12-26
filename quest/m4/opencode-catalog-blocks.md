# [S] Read OpenCode 2.6's Code Mode catalog

## Goal

OpenCode sessions from 2.6.0 on get the same MCP server lines as older ones: a
configured server shows what its catalog text costs and how often it was used,
so `doctor` can again recommend turning off one that was never used.

## Plan

OpenCode 2.6.0 stores the `core/codemode` instruction as
`{header, blocks: [{_tag, path, text}]}`. The reader in `src/opencode.rs` takes
only the older `namespaces` list, so for a new record it finds none and
`src/exposure.rs` records no MCP schema for the session. 2.5.1 still wrote the old
form, and a database can hold both.

- Read both forms. In the new one, `text` is exactly what the model was shown.
  A block of more than one path segment, and a `namespace` block, belong to the
  server its whole first segment names; a text prefix would credit `github` with
  `github-enterprise`'s tools. Pass that name through `server_name`, as the old
  form does, so T3 Code's per-thread suffixes stay one server.
- `header` and the `tool`, `unlisted`, `other` and `more` blocks of top-level
  tools belong to no server. Leave them out as text the report can't attribute,
  as the old form's surrounding text is today.
- An unknown shape is an unreadable record, not an empty catalog. Say so in the
  coverage notes, so the next format change can't hide servers silently.
- Add OpenCode's own `automation` and `machine` namespaces to `BUILT_IN`, after
  checking in the current release which of them can appear in the catalog, and to
  the lists in `docs/reference.md` and `docs/semantics.md`.
- Tests: add a new-form blob to the synthetic database beside the old one, and
  check both give a server the same cost shape, use count and switch.

Source: `packages/core/src/codemode/catalog.ts` at
[v2.6.0](https://github.com/anomalyco/opencode/blob/v2.6.0/packages/core/src/codemode/catalog.ts),
which also converts the old form to the new.

## Role

- code
