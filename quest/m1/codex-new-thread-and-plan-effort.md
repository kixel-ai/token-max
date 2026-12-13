# [M] Support Codex [models.new_thread] and plan_mode_reasoning_effort

## Goal

Read Codex's `[models.new_thread]` (`model`, `model_reasoning_effort`) and `plan_mode_reasoning_effort` config keys during discovery, apply `[models.new_thread]` precedence when resolving Codex default model and reasoning effort, and surface `plan_mode_reasoning_effort` in settings attribution without fabricating an unmeasured main-session effort verdict.

Non-goals: guessing Plan-mode token share or savings when Codex transcripts do not tag Plan-mode turns separately, or changing `sessions` export output.

## Plan

- Decided 2026-12-12 (maintainer, `/quest-plan`): ✅ wire `[models.new_thread]` into Codex default model and reasoning-effort resolution, and discover/surface `plan_mode_reasoning_effort` in settings attribution without changing main-session effort verdicts (rejected: wiring `[models.new_thread]` only and omitting `plan_mode_reasoning_effort`).
- **Config discovery (`src/discovery.rs`, `src/controls.rs`):**
  - Read the `[models.new_thread]` table (`model` and `model_reasoning_effort`) and top-level `plan_mode_reasoning_effort` from Codex `config.toml` layers (managed, user, project, and T3-injected profiles), preserving each setting's originating file/scope for attribution and `--defaults` handling.
  - Honor Codex's documented precedence from the [Codex configuration reference](https://developers.openai.com/codex/config-file/config-reference/) (highest to lowest):
    1. Explicit per-run overrides (`--model`, `--config`, `--profile`), which bypass both `model` and `model_reasoning_effort` inside `[models.new_thread]`.
    2. `[models.new_thread]` (`model`, `model_reasoning_effort`), overriding standard user/project defaults for new local threads.
    3. Standard user/project `model` and `model_reasoning_effort` settings.
- **Effort resolution & reporting (`src/effort.rs`, `src/doctor.rs`, `src/report.rs`):**
  - Update Codex default model/effort resolution in `src/effort.rs` to consult `[models.new_thread]` with exact owner attribution so `doctor` and `vibes` report the true active default and offer edits against the controlling key/file (or explain when a managed `[models.new_thread]` outranks a user edit).
  - Surface configured `plan_mode_reasoning_effort` in settings details/attribution alongside the main-session effort note without altering main-session default effort acceptance or inventing unmeasured Plan-mode savings.
- **Verification:** add synthetic tests covering `[models.new_thread]` overriding user/project defaults, profile/explicit override bypassing both `[models.new_thread]` fields, managed `[models.new_thread]` outranking user config in `doctor`, and `plan_mode_reasoning_effort` discovery/reporting with unchanged main-session verdicts. Update `docs/semantics.md` and `docs/reference.md`, and run `just check`.
