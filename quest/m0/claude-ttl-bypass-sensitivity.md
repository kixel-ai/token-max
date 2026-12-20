# [M] Guard Claude TTL recommendations against settings-bypassed traffic

## Goal

Stop `token-max doctor` from recommending or applying a Claude cache-TTL settings edit (for both Main and Subagent buckets) whose direction reverses when requests that may have bypassed user settings are held fixed at their observed TTL. Preserve `--defaults` behavior and genuine historical settings transitions without hardcoding `sdk-cli`, skill names, or transcript paths.

Non-goals: changing Quest's reviewer `--setting-sources ""` isolation; guessing launch provenance from `entrypoint`, skill names, or file location; changing OpenCode TTL checks (OpenCode records no write lifetime).

## Plan

Decided 2026-12-20 (maintainer, `/quest-import`): ✅ Plan (Main + Subagent sensitivity): hold suspected settings-bypassed traffic fixed and downgrade uncertain Claude TTL edits to advisory so doctor never offers a reversing edit (rejected: Subagent-only guard; closing as documented caveat).

Context: Quest launches Claude Code reviews with `--setting-sources "" --settings '{"crossSessionInbound":"refuse"}'`, bypassing `~/.claude/settings.json` (`subagentPromptCacheTtl: "1h"`) so those review subagents request and write at `5m`. Today `ttl_check()` (`src/replay.rs`) replays every request at both `5m` and `1h`, allowing bypassed `5m` traffic to flip a `1h` profile recommendation to `5m` (`Action::Change`), which increases actual cache cost on profile-controlled traffic. Precedent: `t3::constrain` (`src/t3.rs`) downgrades controls to `Action::Advisory` when T3 `launchArgs` pass `--settings`/`--setting-sources`, and `TIER_SENSITIVITY` (`src/report.rs`) withholds a winner when sensitivity reverses it.

Implementation steps:
1. **Capture `promptCacheRequested` (`src/reader.rs`, `src/model.rs`):**
   - Parse Claude assistant records' `"promptCacheRequested"` (`"5m"` or `"1h"`) into `requested_ttl: Option<Ttl>` on `RequestMeta` (interned/shared, retaining no prompt or reply text).
   - Existing `observed_ttl(p)` (`src/cache.rs`) already identifies unambiguous `5m` vs `1h` cache writes from `ephemeral_5m_input_tokens` / `ephemeral_1h_input_tokens`.
   - For Claude checks when `!scan.defaults` and `current.value == Some(current_ttl)`, classify a selected part `p` in `bucket` (both `Bucket::Main` and `Bucket::Subagent`) as TTL-mismatched whenever `r.requested_ttl.is_some_and(|t| t != current_ttl)` or `observed_ttl(p).is_some_and(|t| t != current_ttl)`. Never hardcode `entrypoint` (`sdk-cli`), `attributionSkill`, or transcript paths.
   - Skip profile-mismatch classification under `scan.defaults == true`: `--defaults` pretends user settings files are unset (e.g., `5m` for subagents) while real transcripts ran under the user's real settings (`1h`), so observing `1h` under `--defaults` is not a settings bypass.
2. **Add mismatch-fixed sensitivity replay and advisory downgrade (`src/scenarios.rs`, `src/replay.rs`, `src/model.rs`):**
   - Keep the existing all-traffic replay (`comparison_cost`, `comparison_estimate`, `cost`) as the separately labeled all-traffic counterfactual.
   - When `!scan.defaults`, `profile.harness == Harness::Claude`, `current.value == Some(current_ttl)`, and at least one selected part in `bucket` is TTL-mismatched, run a paired sensitivity replay holding each mismatched part fixed at its observed/requested TTL (preferring `observed_ttl(p)`, falling back to `r.requested_ttl`; if both are present and disagree, hold it fixed/unknown rather than assuming profile control) across both the `5m` and `1h` scenarios so its cache cost is identical in both scenarios and cancels.
   - Store the sensitivity result in `TtlSensitivity` (`src/model.rs`) — mismatched request/part counts, mismatch-fixed `comparison_cost` / `comparison_estimate`, `one_hour_savings_usd`, and whether the winner reversed or disappeared.
   - Compare the all-traffic winner against the mismatch-fixed winner:
     - Whenever they disagree (for example, all-traffic favors `5m` while mismatch-fixed favors `1h`, ties at `$0`, or leaves no priced matching winner; or all-traffic says `Keep` while mismatch-fixed flips to `Change`), downgrade `base.action` to `Action::Advisory`, clear `base.recommended = None`, `base.savings_usd = None`, `base.monthly_savings_usd = None`, and `base.upgrade = None`, and add an explicit uncertainty reason explaining that holding TTL-mismatched requests fixed reverses or removes the winner.
     - Existing callers automatically honor `Action::Advisory` with `recommended: None`: `report::recommendations` (`src/report.rs`) skips it (`Mark::Unknown`), so `doctor` offers no settings patch and adds `$0` to the actionable savings total; `idle::ttls_after` (`src/idle.rs`) keeps `current` instead of propagating a reversed TTL into idle, keepalive, or compaction checks; `defaults::check` (`src/defaults.rs`) marks it `Saving::NotMeasured`.
     - When both all-traffic and mismatch-fixed agree on the same winner (including a genuine historical `5m -> 1h` transition where default windowing `default_since` starts at the transition with zero mismatched selected parts, or an explicit `--since` spanning both periods where both favor the same TTL), preserve the normal `Keep`/`Change` verdict and `--defaults` savings while exposing the sensitivity range in `--details`.
3. **Surface sensitivity in report and docs (`src/report.rs`, `src/doctor.rs`, `docs/semantics.md`, `docs/reference.md`):**
   - Update `src/report.rs` (`CheckResult::Ttl` evidence for `Mark::Unknown` and `--details` sensitivity lines) so a mismatch-downgraded TTL check explains plainly that all-traffic replay and holding TTL-mismatched requests fixed disagree on the winner (not the generic no-requests message), and prints both the all-traffic replay and the mismatch-fixed sensitivity range as separately labeled diagnostics in `--details`.
   - Document Claude Main + Subagent TTL mismatch sensitivity and advisory downgrade rules in `docs/semantics.md` and `docs/reference.md`.
4. **Add synthetic regression fixtures (`src/replay.rs`, `src/report.rs`, `src/doctor.rs`, CLI test):**
   - **Two-session reversal (Subagent and Main):** Pin the issue's exact reproduction (`subagentPromptCacheTtl: "1h"`, standard `claude-opus-5-5`, one `1h` subagent writing 100,000 tokens and reading 100,000 ten minutes later [$0.82 vs $1.00], plus one single-request `5m` subagent writing 100,000 tokens with `promptCacheRequested: "5m"` [$0.50 vs $0.80]), plus an equivalent Main-bucket reversal. Assert the all-traffic replay (`5m $1.50` vs `1h $1.62`) and mismatch-fixed replay (`5m $1.50` vs `1h $1.32`), `Action::Advisory` with `recommended: None`, `$0` actionable savings total, no settings patch offered by `doctor`, and exit code `0`.
   - **Genuine historical `5m -> 1h` settings transition:** Cover both default windowing (no `--since`, `default_since` starts at the transition -> zero mismatch, normal verdict and `--defaults` savings preserved) and explicit `--since` spanning both periods (preserving the verdict when both periods agree on the winner while showing the sensitivity range, and downgrading to `Action::Advisory` with no patch when the older `5m` traffic reverses the newer `1h` traffic).
   - **`--defaults` preservation:** Verify `doctor --defaults` on a profile whose real settings are `1h` (all transcripts observing `1h`) still compares `5m` vs `1h` normally without treating real `1h` traffic as settings-bypassed.

## Closes

- [#495](https://github.com/kixel-ai/token-max/issues/495)
