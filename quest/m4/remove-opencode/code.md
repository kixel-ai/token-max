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
  - In `src/rows.rs`, remove `Site::Inline` arms (`lines 101, 137, 280`), collapse `ttl_key_for` / `ttl_attribution_key` (`lines 198-227`) back into a single `ttl_key` (updating `src/t3.rs:3042` to call `ttl_key`), delete the OpenCode-only tests by name (`only_opencode_ttl_rows_ignore_notes_and_require_a_direct_key`, `opencode_ttl_attribution_shares_file_backed_inline_owners`, `jsonc_file_owners_share_a_line`), and trim `"/b/opencode.jsonc"` from the remaining `owner_file` test while keeping `#[cfg(unix)] fn aliases_resolve_on_each_compound_row_component` intact.
- `src/cli.rs`:
  - Remove `--opencode-dir` (`lines 65, 158, 204, 1159, 1185, 1258, 2318`), remove `opencode` from `--harness` help/error strings (`lines 197, 1953`), and drop OpenCode from help prose (`lines 90, 107, 111, 212, 214, 251, 288, 352-353`).
- `src/discovery.rs` & `src/controls.rs`:
  - Remove `OPENCODE_DB` (`discovery.rs:29, 138`), `DiscoveryOptions::{opencode_dirs, opencode_system_dir, opencode_managed_preferences}` (`lines 54-55, 71-74, 109, 116-117, 254, 3987-3992, 4336, 4343-4344`), `opencode_system_directory` and `opencode_managed_preferences_paths` (`lines 597-630`), `pretended`/`parse_config`/`profile` OpenCode branches (`lines 290-292, 556, 4056-4062`), `Harness::OpenCode` match arms (`lines 168, 2870, 3349, 3875-3882`), and `project_resets`/`real_global`/`cache_stack` initializers (`lines 3659-3661`). Update `unreplayed` comments to refer only to Antigravity.
  - Keep `only_a_state_file_read_as_one_gets_its_larger_budget` (`src/discovery.rs:4630`), porting its `settings(&file, Harness::OpenCode)` call to `Harness::Claude` and updating its comment.
  - Remove `crate::opencode::VARIABLES` from `src/controls.rs:128`, `Harness::OpenCode` arm (`line 2373`), and `OPENCODE_CONFIG_CONTENT` test entries (`lines 2540, 2550`).
- `src/sqlite.rs`:
  - Remove `Store::OpenCode` (`lines 42-81`), keeping only Antigravity `conversation_summaries.db` handling (simplify `Store` or turn it into a direct Antigravity helper).
- `src/reader.rs`, `src/exposure.rs`, `src/window.rs`, `src/sessions.rs`:
  - Delete `Reader::opencode` (`src/reader.rs:1537-1740`), `opencode_projects` field and `--defaults` project-reset block (`lines 1371-1373, 3239, 3351-3355, 3400, 3528-3571`), and `Harness::OpenCode` arms (`lines 1068, 1181, 2069`).
  - Delete `Exposure::opencode` (`src/exposure.rs:994-1134`) and `Harness::OpenCode` arm (`line 952`) and `src/exposure/scan_tests.rs:125`.
  - Remove `Harness::OpenCode` arms in `src/window.rs:232, 716` and `src/sessions.rs:91`. Keep `descendants_follow_database_parents_and_stop_at_cycles` (`src/sessions.rs:2111`), removing only its `opencode_database` fixture and `ses_*` expectations while preserving all Antigravity coverage (keep `Sessions::recorded` if Antigravity still uses it).

### 3. Pricing, replays, context, subagents, vibes, doctor, report, audit, skill, and T3

- `src/prices.rs` & `src/prices/test.rs`:
  - Remove `Harness::OpenCode` from `lines 1468, 1691` (simplifying to `r.harness == Harness::Antigravity` and trimming OpenCode comments).
  - Delete `uncached_instructions` (`src/prices.rs:1044`) and remove only its seven `uncached_instructions` assertions (`lines 853-859`) from `model_name_rules_follow_the_documented_patterns` in `src/prices/test.rs` (keeping the surrounding `write_billing` and `threshold` assertions), since its only caller was `vibes::opencode_upgrade`.
  - **Preserve coverage** in `src/prices/test.rs:1711` (`a_charge_tells_missing_usage_from_a_missing_rate`): switch it from `Harness::OpenCode` + `"opencode"`/`"zen-plain"` to a remaining harness (e.g., `Harness::Antigravity` with a synthetic cache-rate-less model in `test/fixtures/prices.json`), and drop the unused `"opencode"` block from `test/fixtures/prices.json:147`. Update comment at `src/prices/test.rs:1194`.
  - Do **not** edit `src/prices/models.json` or `src/prices/retired.json`.
- `src/replay.rs`, `src/scenarios.rs`, `src/cache.rs`, `src/keepalive.rs`, `src/compaction.rs`, `src/memory.rs`:
  - `src/replay.rs`: remove `OPENCODE_TTL_CONTROLS`, `OPENCODE_TTL_SOURCE`, `opencode` branches in TTL replay (`lines 41-59, 765-975`), `WRITE_LIFETIME` filter (`line 885`), and delete `opencode_json_and_jsonc_ttl_owners_share_native_and_t3_evidence` by name.
  - `src/scenarios.rs`: simplify `line 15` to `r.harness == Harness::Claude` and delete the OpenCode compaction boundary check (`lines 250-255`).
  - `src/cache.rs:437-444`: remove OpenCode default `"standard"` speed fallback.
  - Remove `Harness::OpenCode` match arms in `src/keepalive.rs:863, 883, 1269`, `src/keepalive/test.rs:22`, `src/compaction.rs:629, 1484, 2377`, `src/memory.rs:207`.
- `src/context.rs`, `src/context/test.rs`, `src/defaults.rs`, `src/mcp.rs`, `src/mcp/test.rs`:
  - `src/context.rs`: delete `Rules`, `opencode_pieces`, `project_reset`, `MANAGED_UNRESOLVED`/`policy_file_covers`/`setting_file` handling, and OpenCode directory/slack/linkage branches (`lines 111, 234-305, 426, 823-935, 1060, 1115-1280, 1413, 1427, 1525, 1936, 2005-2020, 3700-3720`).
  - `src/context/test.rs`: delete `a_project_reset_names_a_line_only_when_every_request_ran_under_its_file`, `managed_policy_keeps_a_project_reset_off_under_defaults`, and their OpenCode helpers (`holder`, `docs`, `file`) — deleting the file and `#[cfg(test)] mod test;` only if no other tests exist in it after PR `#553`.
  - `src/defaults.rs`: remove OpenCode TTL default (`line 96`), `opencode::policy_covers`/`feature`/`ControlValue::Rule`/`policy_file_covers` logic (`lines 259-275, 319-329, 376-379, 444, 465-475`), and drop OpenCode from the no-difference message (`lines 696, 820`).
  - `src/mcp.rs:92, 115-117`: remove `Harness::OpenCode` arms. Delete `an_opencode_server_needs_nothing_past_its_switch` in `src/mcp/test.rs` by name.
- `src/subagents.rs`, `src/descriptions.rs`, `src/version.rs`, `src/vibes.rs`:
  - `src/subagents.rs`: delete `opencode_source`, `AgentDefinition::{key, provider}` usages, `Harness::OpenCode` arms (`lines 604-606, 1077-1130, 1281-1290, 1558`), and delete `an_opencode_definition_owns_its_model_only_through_its_provider` by name.
  - `src/descriptions.rs`: delete OpenCode TTL, memory, and subagent descriptions (`lines 52-54, 103, 255-263`).
  - `src/version.rs`: remove `Needs::opencode` (`lines 183-188`), `Harness::OpenCode` arms (`lines 74-78, 205`), and comment (`line 103`).
  - `src/vibes.rs`: delete `OPENCODE_PROMPT_CACHE`, `OPENAI_PROMPT_CACHING`, `GPT_6_2_INSTRUCTIONS`, `OPENCODE_PROMPT_REPORT`, `opencode_upgrade` (`lines 120-182`), and `Harness::OpenCode` arm (`line 116`).
- `src/doctor.rs`, `src/report.rs`, `src/audit.rs`, `src/skill.rs`:
  - `src/doctor.rs`: remove `setting_file`, `MANAGED_UNRESOLVED`, `TTL_KEY`, `secret_opencode`, `opencode::edit`, `opencode::parse_config`, `Harness::OpenCode` arms (`lines 4, 471-475, 775-785, 871-876, 1176, 1222, 1266-1269, 1351, 1430, 1751, 4348, 4410-4425, 4703-4706, 4722, 7752`), and update opening prompt (`line 2810`: drop `OpenCode`). Delete `the_confirm_masks_opencode_credentials_past_its_comments` by name; keep `the_confirm_masks_secret_toml_values_and_keeps_the_rest` untouched, and in `the_confirm_masks_credential_helpers_the_account_and_url_tokens` remove only its two `secret_opencode` assertions while preserving the Claude credential-helper, account, and URL masking assertions.
  - `src/report.rs`: remove `databases()`, simplify `no_history(scan)` to `scan.snapshots.is_empty()` (`lines 7935-7950`), remove `vibes::opencode_upgrade` call (`line 9845`), `MANAGED_UNRESOLVED`, `project_resets`, `setting_file`, `Harness::OpenCode` arms (`lines 799, 2435, 2867, 4075, 4101, 4671, 4853, 4870, 5010, 7776, 7958, 8161, 8830-8845, 9197, 9305-9430, 10172-10210, 10606, 16560, 16684`), and drop `--opencode-dir` / `OpenCode` from user-facing messages.
  - `src/audit.rs`: remove `Harness::OpenCode` arms (`line 1274`, etc.) and update `unaudited` unit tests (`lines 1356-1365`) to test Antigravity.
  - `src/skill.rs`: remove `Harness::OpenCode` arms, `WHAT` / error copy (`lines 62, 199, 285, 295, 386-399, 406, 415, 459, 599`), and update `opencode_and_antigravity_find_the_skill_where_they_read_skills` (`line 842`) to cover Antigravity only.
- `src/t3.rs` & `src/t3/test.rs`:
  - Remove `"opencode" => Some(Harness::OpenCode)` from `driver_harness` (`line 282`), `OPENCODE_LOCATIONS` (`lines 77-84, 516, 763, 1219`), `CONFIG_CONTENT` handling (`lines 517, 1198-1202`), `opencode_instance` (`lines 822-824, 1169-1255`), `Native::opencode` (`lines 1474-1485`), `Harness::OpenCode` arms (`lines 1647, 2086, 2119`), and `'opencode'` from `PROVIDER_THREADS` SQL (`line 1679`).
  - **Keep** `"opencode"` in `TEXT_FALLBACK` (`line 33`), `DEFAULT_DISABLED_DRIVERS` (`line 44`), and `"opencode" => "opencode/big-pickle"` (`line 610`) so T3's own text-generation fallback stays faithful while an enabled `opencode` instance falls into the `None` arm (`T3 instance <id> (opencode) is unsupported; its spend is excluded`), matching `cursor`/`grok`/`pi`.
  - Delete ONLY the OpenCode-specific T3 tests by name: `a_t3_opencode_instance_owns_the_sessions_its_threads_name_and_their_subagents`, `a_t3_opencode_instance_reads_inline_config_from_its_own_environment`, `a_t3_opencode_instance_s_warming_comes_from_its_own_config` in `src/t3.rs`, and `opencode_project_resets_reach_only_the_profiles_that_ran_there` in `src/t3/test.rs` (keeping `snapshot_errors_keep_the_category_without_sqlite_text`).
  - **Keep** `a_t3_antigravity_instance_owns_its_private_history` and `an_antigravity_instance_reads_only_its_threshold_and_never_fails_on_it` in `src/t3.rs` untouched, **keep and port** `unselected_harnesses_t3_instances_are_never_read` (`src/t3.rs:5512`) from an invalid OpenCode database to an invalid Antigravity database (or another remaining harness), and add a test confirming an enabled T3 `opencode` instance is reported as unsupported and excluded.
- `src/test_support.rs`, `tests/cli.rs`, `tests/ssh.rs`:
  - In `src/test_support.rs`: remove `OPENCODE_START`, `opencode_database`, and the OpenCode fields on `DiscoveryOptions`/`Profile` (`lines 244, 251-252, 379-381`), while **keeping `sqlite_writer`** (`line 624`), which Antigravity, T3, and sessions tests share.
  - In `tests/cli.rs`: remove OpenCode `DiscoveryOptions` fields (`lines 230, 237-238, 2042, 2049-2050`), delete ONLY the four OpenCode-specific tests by name (`sessions_exports_an_opencode_database_the_directory_flag_selects`, `sessions_prices_only_the_output_of_a_step_recorded_at_its_context_size`, `vibes_advises_an_opencode_upgrade_when_its_latest_session_ran_gpt_6_2_or_later_before_2_3_2`, `defaults_name_each_opencode_project_file_that_turns_a_feature_off`), and keep and update the mixed tests (`audit_covers_the_current_repository_and_prints_no_transcript_text`, `skill_install_writes_the_stub_once_per_directory_and_keeps_edits`, `sessions_read_only_the_selected_harnesses`, plus `--harness` and `vibes` token-audit skill assertions at `lines 449, 1359`) for Claude Code, Codex and Antigravity.
  - In `tests/ssh.rs`: keep and update `audits_from_every_host_rank_together_with_each_pointer_on_its_host` (`line 2319`) and `sessions_select_harnesses_on_each_host_before_scanning` (`line 2586`) to test Antigravity instead of OpenCode.

### 4. Verification

- Run `just check` (includes `quest check`, `just lockfile`, `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `just prices-test`, `cargo test --locked`, and `just zero-network` on Linux).
- Run `rg -i opencode src/ tests/ test/ Cargo.toml flake.nix` and confirm the only remaining matches are `src/t3.rs`'s T3 driver schema entries (`TEXT_FALLBACK`, `DEFAULT_DISABLED_DRIVERS`, `text_generation` fallback, and its unsupported-driver test) plus `src/prices/{models,retired}.json` (`models.dev` provider IDs).

## Role

- code
