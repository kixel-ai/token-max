# [M] Fix pre-launch security, untrusted-input, and secret-masking gaps

## Goal

`token-max` never leaks Git remote query or fragment tokens, never hangs or
OOMs on untrusted project configs, globs, or oversized transcript lines, never
executes untrusted repo hooks via `git status`, masks every secret field in
diffs with `0600` backups and random temp names, allowlist-filters environment
variables at ingestion, and aligns `src/cli.rs` with `docs/semantics.md` on
tool and skill descriptions.

## Plan

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit):

- ✅ Fix all concrete pre-launch security, privacy, and secret-masking gaps in
  `m1` gating [Release 0.1.1](/quest/m1/release-0.1.1.md) and
  [site promotion](/quest/m2/promote-site.md) (rejected: defer to `m2`).
- ✅ Keep first-sentence tool and skill descriptions in `src/exposure.rs` and
  fix `src/cli.rs:120` wording to match `docs/semantics.md` (rejected: drop
  descriptions from `exposure.rs`).

Findings and fixes (with culprit PRs where known):

- **Git remote query/fragment token leak** (culprit:
  [kixel-ai/token-max#92](https://github.com/kixel-ai/token-max/pull/92)):
  `repository::url()` (`src/repository.rs:24-46`) strips userinfo (`user@`)
  but preserves `?query` and `#fragment`, whereas `repository::canonical()`
  strips them because they can hold tokens. Strip `?query` and `#fragment` in
  `repository::url()` too, and add a unit test.
- **OpenCode `glob()` ReDoS** (culprit:
  [kixel-ai/token-max#283](https://github.com/kixel-ai/token-max/pull/283)):
  `src/opencode.rs:375-394` uses naive recursive `*` matching on untrusted
  project `.opencode/opencode.json` rules. Replace with a linear iterative
  two-pointer glob matcher, cap pattern length, and add a regression test for
  repeated `*` patterns.
- **Unbounded reads and FIFO/device hangs on untrusted configs and transcript
  lines**: add a shared `safe::read_regular_capped(path, max_bytes)` helper
  (`O_NONBLOCK` on Unix, `metadata.is_file()`, `Read::take`) and use it for
  project config and `.git/config` reads (`discovery.rs`, `t3.rs`,
  `antigravity.rs`, `repository.rs`, `reader.rs`). Cap single-line buffers in
  `Records::next` (`src/reader.rs:670-700`) and `antigravity::read_transcript`
  (`src/antigravity.rs:475-483`), treating oversized lines as unreadable. Add
  regression tests (including a Unix FIFO named pipe).
- **Untrusted repo `git status` execution** (culprit:
  [kixel-ai/token-max#139](https://github.com/kixel-ai/token-max/pull/139)):
  `doctor::git_keeps()` (`src/doctor.rs:2319-2348`) invokes `git status` on a
  file's directory before confirmation, which can run configured `core.fsmonitor`,
  hooks, or external clean filters (`filter.*.clean`) in a same-UID untrusted
  repo. Remove the `git_keeps()` / `git status` shortcut and always back up
  existing settings files to `<file>.token-max.bak` before writing, updating
  `docs/reference.md#backups` accordingly.
- **Diff secret masking, backup permissions, and temp names** (culprit:
  [kixel-ai/token-max#139](https://github.com/kixel-ai/token-max/pull/139),
  [#283](https://github.com/kixel-ai/token-max/pull/283)):
  - Expand `secret_json` (`src/doctor.rs:4385-4539`) to mask `apiKeyHelper`,
    `oauthAccount`, `otelHeadersHelper`, `awsAuthRefresh`,
    `awsCredentialExport`, and `gcpAuthRefresh`.
  - Apply URL credential and query-parameter masking in the JSON preview path
    shared by both Claude (`secret_json`) and OpenCode (`secret_opencode`), so
    remote MCP URLs with query tokens or userinfo are masked in both Claude
    and OpenCode previews (including `--diff`).
  - Expand `mask_toml` to mask `model_providers.*.http_headers`,
    `model_providers.*.query_params`, `profiles.*.mcp_servers.*`, and URL
    credentials/query parameters, and fail closed (masked placeholder) on
    parse error instead of returning raw text.
  - Clamp `.token-max.bak` file permissions to `mode & 0o600` on Unix.
  - Replace PID-only temp names (`doctor.rs:2206`, `doctor.rs:2226`,
    `skill.rs:209`) with random suffixes.
- **Environment allowlisting at ingestion**: filter `std::env::vars_os()` in
  `DiscoveryOptions::host()` (`src/discovery.rs:64-71`) and
  `ScopedEnvironment` (`src/controls.rs:93-110`) to the keys `token-max`
  actually reads so unrelated secrets (`ANTHROPIC_API_KEY`,
  `AWS_SECRET_ACCESS_KEY`) never enter analysis structs. Derive the allowlist
  from the key constants/tables declared by the readers themselves (rather
  than a separate hand-copied list) and test that no reader-used variable
  (such as `DISABLE_AUTO_COMPACT`) is dropped.
- **Privacy help wording** (culprit:
  [kixel-ai/token-max#144](https://github.com/kixel-ai/token-max/pull/144)):
  update `src/cli.rs:120` from "Never retains or prints prompt, reply or
  component text" to state that prompts and replies are never retained or
  printed while tool/skill first-sentence descriptions are configuration
  metadata, matching `docs/semantics.md:22-23`.

## Related

- [Harness plumbing](/quest/m2/harness-plumbing.md) - carries the SQLite `SQLITE_LIMIT_LENGTH`, `SQLITE_DBCONFIG_DEFENSIVE`, and `type = 'table'` hardening
- [Re-review edges](/quest/m2/rereview-edges.md) - carries `repository::canonical` `@` and `ext::` remote edge cases
