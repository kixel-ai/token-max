# [M] Group report rows on typed SettingOwner

## Goal

Unify `src/rows.rs` and its callers on typed `SettingOwner` grouping keys so
display-string extension parsing (`file_prefix`) and the split between
`ttl_owner` and `ttl_group_key` are deleted without altering existing grouping
behavior.

Boundary: preserve existing grouping and symlink-canonicalization semantics for
every `SettingOwner` / `Site` variant across `.json`, `.jsonc`, `.toml`, and
non-file owners. Any grouping change is a compatibility decision, not an
incidental refactor.

## Plan

Context (verified against `main`):

- `src/owner.rs:13-131` defines `SettingOwner` (`site: Site`, `notes: Vec<Note>`),
  `Site`, and `SettingOwner::setting()` (`src/owner.rs:106-111`).
- `src/rows.rs:50-207` still formats `SettingOwner` values to strings and splits
  them on `[".json:", ".jsonc:", ".toml:"]` in `file_prefix` (`src/rows.rs:106-113`)
  for `groups`, `key`, `canonical`, `owner_file`, `window_owner`, `ttl_owner`,
  and `compaction_owner`, while `ttl_group_key` / `ttl_groups` (PR #499) bypass
  extension sniffing via `SettingOwner::setting()`.
- Callers span 22 files under `src/`: `advisor.rs`, `background.rs`, `bash.rs`,
  `compaction.rs`, `context.rs`, `controls.rs`, `discovery.rs`,
  `discovery/tests/test.rs`, `effort.rs`, `fable.rs`, `fast.rs`, `idle.rs`,
  `inbound.rs`, `keepalive.rs`, `lsp.rs`, `memory.rs`, `model.rs`, `replay.rs`,
  `report.rs`, `subagents.rs`, `t3.rs`, and `turn_end.rs`.

Catches to handle carefully:

1. `SettingOwner::setting()` (`src/owner.rs:106-111`) currently returns `Some`
   only for `Site::Key`, whereas `rows::file_prefix` (`src/rows.rs:106-113`)
   also matches:
   - `Site::InstanceEnv` (displayed as `{file}:providerInstances.{id}.environment.{variable}`),
   - `Site::Inline` wrapping a file-backed `Site` (displayed as `{source}:{key}`),
   - `Site::Composite` values whose formatted text starts with a rooted
     `.json:`, `.jsonc:`, or `.toml:` path (such as `src/controls.rs:678` and
     `src/discovery.rs:2324`).
   Meanwhile `Site::File` displays without a trailing `:`, so callers like
   `rows::settings_key` currently synthesize `format!("{}:", p.settings_file)`.
2. `SettingOwner`'s `Display` output appends `notes: Vec<Note>`, so string-based
   `rows::groups` distinguishes profiles whose `SettingOwner` differs only in
   `notes`, whereas `ttl_group_key` calls `ttl.owner.setting()` and ignores
   `notes`. Audit every caller to preserve intended grouping semantics for
   `notes`, `ttl_owner`, and `ttl_group_key` before unifying them.
3. `rows::canonical` resolves symlinks via `discovery::realpath` on every line
   of composite/multi-part owners such as `compaction_owner` (and direct
   `rows::canonical` callers in `advisor.rs`, `discovery.rs`, and `idle.rs`).
   Typed canonicalization must resolve every file path inside compound keys,
   not only the first owner.

Implementation sequence:

1. Pin every `Site` variant's current grouping, `owner_file`, `notes`, and
   symlink-canonicalization behavior in unit tests in `src/rows.rs` (covering
   mixed `.json`, `.jsonc`, `.toml`, `Site::Key`, `Site::File`,
   `Site::InstanceEnv`, `Site::Inline`, `Site::Composite`, non-file owners, and
   disabled or unresolved T3 instances) before migrating any caller.
2. Replace string-based grouping and `rows::canonical` with typed owner keys
   that canonicalize file paths directly without extension sniffing, covering
   single owners, file-only switches (`settings_key`), and compound keys
   (`compaction_owner`, `ttl_owner`, `bash::owner`, `effort`, `advisor`,
   `idle`, `keepalive`, `turn_end`, `t3::unsettled_for`).
3. Migrate all callers across `src/`, delete `file_prefix`, and unify
   `ttl_owner` and `ttl_group_key` into one typed TTL grouping path.
4. Run `just check` and verify report, replay, and doctor suites keep identical
   grouping across mixed `.json`, `.jsonc`, and `.toml` fixtures.

## Closes

- [#512](https://github.com/kixel-ai/token-max/issues/512) - group report rows on typed SettingOwner instead of string-parsing display text

## Related

- [Audit the code](/quest/recurring/audit-code.md) - m3 code audit that filed #512
