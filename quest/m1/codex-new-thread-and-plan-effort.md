# [M] Support Codex [models.new_thread] and plan_mode_reasoning_effort

## Goal

Read Codex's `[models.new_thread]` (`model`, `model_reasoning_effort`) and `plan_mode_reasoning_effort` config keys during discovery, apply `[models.new_thread]` precedence when resolving Codex default model and reasoning effort, and surface `plan_mode_reasoning_effort` in settings attribution without fabricating an unmeasured main-session effort verdict.

Non-goals: guessing Plan-mode token share or savings when Codex transcripts do not tag Plan-mode turns separately, or changing `sessions` export output.

## Plan

- Decided 2026-12-12 (maintainer, `/quest-plan`): ✅ wire `[models.new_thread]` into Codex default model and reasoning-effort resolution, and discover/surface `plan_mode_reasoning_effort` in settings attribution without changing main-session effort verdicts (rejected: wiring `[models.new_thread]` only and omitting `plan_mode_reasoning_effort`).
- Maintainer (/quest-run, 2026-12-12): ✅ Resolve saved defaults for native local threads. Keep T3 thread selection unknown. Document unobserved CLI overrides without parsing launch arguments or inferring overrides from recorded models. Test named profiles, including selection alone bypassing the table.
- Maintainer (/quest-run, 2026-12-12): ✅ Resolve each nested field across trusted scopes before its top-level fallback, then use the recorded model and catalog as before. Test partial tables, competing owners, unknown trust, `--defaults` and an accepted nested vibes edit followed by rediscovery through the existing TOML edit path.
- Maintainer (/quest-run, 2026-12-12): ✅ Show each profile's configured Plan-mode effort and owner separately in details. Preserve main-effort grouping and verdicts.
