# [M] Remove OpenCode harness support from the CLI, library and tests

## Goal

Remove `Harness::OpenCode`, `src/opencode.rs`, `--opencode-dir`, `--harness
opencode`, `OPENCODE_*` environment variables, OpenCode discovery, database
reading, exposure tracking, Anthropic TTL replay, `vibes` OpenCode upgrade
card, T3 OpenCode instance support, OpenCode-only model types, and OpenCode
tests from `token-max`, leaving `just check` green.

Use a breaking `!` PR title (removing public CLI flags, public library
enum/struct items, and `"opencode"` from `sessions` JSON).

## Plan

This removal is atomic because deleting `Harness::OpenCode` and `src/opencode.rs`
must update every exhaustive `Harness` match and private module caller in one
pass under `cargo clippy --locked --all-targets -- -D warnings`.

### 1. Preserve Antigravity JSONC parsing and trim `Cargo.toml` / metadata

- `src/antigravity.rs:1247` currently calls `crate::opencode::parse_config(text)`.
  Move `parse_options()` and `parse_config(text: &str) -> Option<Value>` from
  `src/opencode.rs:109-131` into `src/antigravity.rs` (not `src/json.rs`, which
  is shared with `build.rs`).
- `Cargo.toml`:
  - Line 6: drop `OpenCode` from `description` (`Claude Code, Codex and Antigravity histories`).
  - Line 21: drop the OpenCode-only `"cst"` feature from `jsonc-parser`,
    keeping `jsonc-parser = { version = "0.34.2", default-features = false, features = ["serde"] }`.
    Update `Cargo.lock` (`cargo check` / `cargo update` not needed beyond lock refresh for feature trim if any).
  - Keep `rusqlite` (still used by Antigravity, T3, and tests).
- `flake.nix:2` and `src/lib.rs:1`: drop `OpenCode` from the descriptions, and
  remove `mod opencode;` from `src/lib.rs:38`.
- Delete `src/opencode.rs`.

### 2. Core model, CLI, discovery, reader, exposure, and SQLite

- `src/model.rs`:
  - Remove `Harness::OpenCode` (`lines 229-289`, update `Harness::ALL` to `[Harness; 3]`, `as_str`, `product`, `replayed`, `own_reader`). Every remaining harness replays compaction, so delete `Harness::compaction_replayed` (`line 277`) and remove its filter in `src/compaction.rs:2232`.
  - Remove OpenCode-only types and fields: `Profile::{project_resets, real_global, cache_stack}` (`lines 1386-1396`, `1477-1479`), `ProjectReset` (`lines 1399-1407`), `AgentDefinition::{key, provider}` (`lines 1543-1548`), `ControlValue::Rule` (`lines 3421-3426`), `ContextCost::setting_file` (`lines 3547-3549`), and `Category::AppInstructions` (`lines 2961, 2982`, plus `src/exposure.rs:1647` and `src/context.rs:927`).
  - Update doc comments mentioning OpenCode (`lines 621, 1302, 2346`).
- `src/owner.rs` & `src/rows.rs`:
  - Remove `Site::Inline` (`src/owner.rs:37-40, 128`) — it was only constructed by `src/opencode.rs:1136`.
  - In `src/rows.rs`, remove `Site::Inline` arms (`lines 101, 137, 280`), collapse `ttl_key_for` / `ttl_attribution_key` (`lines 198-227`) back into a single `ttl_key` (updating `src/t3.rs:3042` to call `ttl_key`), and delete OpenCode/jsonc tests (`lines 309, 334-366, 372, 553-568`).
- `src/cli.rs`:
  - Remove `--opencode-dir` (`lines 65, 158, 204, 1159, 1185, 1258, 2318`), remove `opencode` from `--harness` help/error strings (`lines 197, 1953`), and drop OpenCode from help prose (`lines 90, 107, 111, 212, 214, 251, 288, 352-353`).
- `src/discovery.rs` & `src/controls.rs`:
  - Remove `OPENCODE_DB` (`discovery.rs:29, 138`), `DiscoveryOptions::{opencode_dirs, opencode_system_dir, opencode_managed_preferences}` (`lines 54-55, 71-74, 109, 116-117, 254, 3987-3992, 4336, 4343-4344`), `opencode_system_directory` and `opencode_managed_preferences_paths` (`lines 597-630`), `pretended`/`parse_config`/`profile` OpenCode branches (`lines 290-292, 556, 4056-4062`), `Harness::OpenCode` match arms (`lines 168, 2870, 3349, 3875-3882`), `project_resets`/`real_global`/`cache_stack` initializers (`lines 3659-3661`), and OpenCode test case (`lines 4633-4643`). Update `unreplayed` comments to refer only to Antigravity.
  - Remove `crate::opencode::VARIABLES` from `src/controls.rs:128`, `Harness::OpenCode` arm (`line 2373`), and `OPENCODE_CONFIG_CONTENT` test entries (`lines 2540, 2550`).
- `src/sqlite.rs`:
  - Remove `Store::OpenCode` (`lines 42-81`), keeping only Antigravity `conversation_summaries.db` handling (simplify `Store` or turn it into a direct Antigravity helper).
- `src/reader.rs`, `src/exposure.rs`, `src/window.rs`, `src/sessions.rs`:
  - Delete `Reader::opencode` (`src/reader.rs:1537-1740`), `opencode_projects` field and `--defaults` project-reset block (`lines 1371-1373, 3239, 3351-3355, 3400, 3528-3571`), and `Harness::OpenCode` arms (`lines 1068, 1181, 2069`).
  - Delete `Exposure::opencode` (`src/exposure.rs:994-1134`) and `Harness::OpenCode` arm (`line 952`) and `src/exposure/scan_tests.rs:125`.
  - Remove `Harness::OpenCode` arms in `src/window.rs:232, 716` and `src/sessions.rs:91` (plus `src/sessions.rs:2128` OpenCode test; keep `Sessions::recorded` for Antigravity if used, else check compiler dead-code warnings).

### 3. Pricing, replays, context, subagents, vibes, doctor, report, audit, skill, and T3

- `src/prices.rs` & `src/prices/test.rs`:
  - Remove `Harness::OpenCode` from `lines 1468, 1691` (simplifying to `r.harness == Harness::Antigravity` and trimming OpenCode comments).
  - Delete `uncached_instructions` (`src/prices.rs:1044`) and its unit test (`src/prices/test.rs:850-860`), since its only caller was `vibes::opencode_upgrade`.
  - **Preserve coverage** in `src/prices/test.rs:1711` (`a_charge_tells_missing_usage_from_a_missing_rate`): switch it from `Harness::OpenCode` + `"opencode"`/`"zen-plain"` to a remaining harness (e.g., `Harness::Antigravity` with a synthetic cache-rate-less model in `test/fixtures/prices.json`), and drop the unused `"opencode"` block from `test/fixtures/prices.json:147`. Update comment at `src/prices/test.rs:1194`.
  - Do **not** edit `src/prices/models.json` or `src/prices/retired.json`.
- `src/replay.rs`, `src/scenarios.rs`, `src/cache.rs`, `src/keepalive.rs`, `src/compaction.rs`, `src/memory.rs`:
  - `src/replay.rs`: remove `OPENCODE_TTL_CONTROLS`, `OPENCODE_TTL_SOURCE`, `opencode` branches in TTL replay (`lines 41-59, 765-975`), `WRITE_LIFETIME` filter (`line 885`), and the OpenCode JSON/JSONC TTL owner test (`lines 1691-1735`).
  - `src/scenarios.rs`: simplify `line 15` to `r.harness == Harness::Claude` and delete the OpenCode compaction boundary check (`lines 250-255`).
  - `src/cache.rs:437-444`: remove OpenCode default `"standard"` speed fallback.
  - Remove `Harness::OpenCode` match arms in `src/keepalive.rs:863, 883, 1269`, `src/keepalive/test.rs:22`, `src/compaction.rs:629, 1484, 2377`, `src/memory.rs:207`.
- `src/context.rs`, `src/context/test.rs`, `src/defaults.rs`, `src/mcp.rs`, `src/mcp/test.rs`:
  - `src/context.rs`: delete `Rules`, `opencode_pieces`, `project_reset`, `MANAGED_UNRESOLVED`/`policy_file_covers`/`setting_file` handling, and OpenCode directory/slack/linkage branches (`lines 111, 234-305, 426, 823-935, 1060, 1115-1280, 1413, 1427, 1525, 1936, 2005-2020, 3700-3720`).
  - `src/context/test.rs`: delete the OpenCode `project_reset` and `managed_policy` tests (if no other tests exist in `src/context/test.rs` after PR `#553`, delete the file and `#[cfg(test)] mod test;` in `src/context.rs`).
  - `src/defaults.rs`: remove OpenCode TTL default (`line 96`), `opencode::policy_covers`/`feature`/`ControlValue::Rule`/`policy_file_covers` logic (`lines 259-275, 319-329, 376-379, 444, 465-475`), and drop OpenCode from the no-difference message (`lines 696, 820`).
  - `src/mcp.rs:92, 115-117`: remove `Harness::OpenCode` arms. Delete `an_opencode_server_needs_nothing_past_its_switch` in `src/mcp/test.rs:334-352`.
- `src/subagents.rs`, `src/descriptions.rs`, `src/version.rs`, `src/vibes.rs`:
  - `src/subagents.rs`: delete `opencode_source`, `AgentDefinition::{key, provider}` usages, `Harness::OpenCode` arms (`lines 604-606, 1077-1130, 1281-1290, 1558`), and `an_opencode_definition_owns_its_model_only_through_its_provider` (`lines 1829-1855`).
  - `src/descriptions.rs`: delete OpenCode TTL, memory, and subagent descriptions (`lines 52-54, 103, 255-263`).
  - `src/version.rs`: remove `Needs::opencode` (`lines 183-188`), `Harness::OpenCode` arms (`lines 74-78, 205`), and comment (`line 103`).
  - `src/vibes.rs`: delete `OPENCODE_PROMPT_CACHE`, `OPENAI_PROMPT_CACHING`, `GPT_6_2_INSTRUCTIONS`, `OPENCODE_PROMPT_REPORT`, `opencode_upgrade` (`lines 120-182`), and `Harness::OpenCode` arm (`line 116`).
- `src/doctor.rs`, `src/report.rs`, `src/audit.rs`, `src/skill.rs`:
  - `src/doctor.rs`: remove `setting_file`, `MANAGED_UNRESOLVED`, `TTL_KEY`, `secret_opencode`, `opencode::edit`, `opencode::parse_config`, `Harness::OpenCode` arms (`lines 4, 471-475, 775-785, 871-876, 1176, 1222, 1266-1269, 1351, 1430, 1751, 4348, 4410-4425, 4703-4706, 4722, 7752`), update opening prompt (`line 2810`: drop `OpenCode`), and delete `the_confirm_masks_opencode_credentials_past_its_comments` (`lines 7654-7710`).
  - `src/report.rs`: remove `databases()`, simplify `no_history(scan)` to `scan.snapshots.is_empty()` (`lines 7935-7950`), remove `vibes::opencode_upgrade` call (`line 9845`), `MANAGED_UNRESOLVED`, `project_resets`, `setting_file`, `Harness::OpenCode` arms (`lines 799, 2435, 2867, 4075, 4101, 4671, 4853, 4870, 5010, 7776, 7958, 8161, 8830-8845, 9197, 9305-9430, 10172-10210, 10606, 16560, 16684`), and drop `--opencode-dir` / `OpenCode` from user-facing messages.
  - `src/audit.rs`: remove `Harness::OpenCode` arms (`line 1274`, etc.) and update `unaudited` unit tests (`lines 1356-1365`) to test Antigravity.
  - `src/skill.rs`: remove `Harness::OpenCode` arms, `WHAT` / error copy (`lines 62, 199, 285, 295, 386-399, 406, 415, 459, 599`), and update `opencode_and_antigravity_find_the_skill_where_they_read_skills` (`line 842`) to cover Antigravity only.
- `src/t3.rs` & `src/t3/test.rs`:
  - Remove `"opencode" => Some(Harness::OpenCode)` from `driver_harness` (`line 282`), `OPENCODE_LOCATIONS` (`lines 77-84, 516, 763, 1219`), `CONFIG_CONTENT` handling (`lines 517, 1198-1202`), `opencode_instance` (`lines 822-824, 1169-1255`), `Native::opencode` (`lines 1474-1485`), `Harness::OpenCode` arms (`lines 1647, 2086, 2119`), and `'opencode'` from `PROVIDER_THREADS` SQL (`line 1679`).
  - **Keep** `"opencode"` in `TEXT_FALLBACK` (`line 33`), `DEFAULT_DISABLED_DRIVERS` (`line 44`), and `"opencode" => "opencode/big-pickle"` (`line 610`) so T3's own text-generation fallback stays faithful while an enabled `opencode` instance falls into the `None` arm (`T3 instance <id> (opencode) is unsupported; its spend is excluded`), matching `cursor`/`grok`/`pi`.
  - Delete OpenCode tests in `src/t3.rs:5445-5785` and `src/t3/test.rs:20-114`, and add/verify a small test confirming an enabled T3 `opencode` instance is reported as unsupported and excluded.
- `src/test_support.rs`, `tests/cli.rs`, `tests/ssh.rs`:
  - Remove `OPENCODE_START`, `opencode_database`, and OpenCode `DiscoveryOptions`/`Profile` fields in `src/test_support.rs:244, 251-252, 379-381, 619-715`.
  - In `tests/cli.rs`: remove OpenCode `DiscoveryOptions` fields (`lines 230, 237-238, 2042, 2049-2050`), delete OpenCode integration tests (`lines 1453-1555, 1825-1935, 4551-4720`), update `vibes`/skill/`--harness`/audit assertions (`lines 449, 1359, 3706-3755, 4053-4065, 4472-4548`) for Claude Code, Codex and Antigravity.
  - In `tests/ssh.rs`: update unaudited/error tests (`lines 2319-2335, 2594-2600`) to use Antigravity (or remove the OpenCode-only sub-cases if Antigravity already covers them).

### 4. Verification

- Run `just check` (includes `quest check`, `just lockfile`, `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `just prices-test`, `cargo test --locked`, and `just zero-network` on Linux).
- Run `rg -i opencode src/ tests/ test/ Cargo.toml flake.nix` and confirm the only remaining matches are `src/t3.rs`'s T3 driver schema entries (`TEXT_FALLBACK`, `DEFAULT_DISABLED_DRIVERS`, `text_generation` fallback, and its unsupported-driver test) plus `src/prices/{models,retired}.json` (`models.dev` provider IDs).

## Role

- code
