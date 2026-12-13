# [S] Align audit tool-output placement with context reasoning offset

## Goal

Align `token-max audit`'s tool-output span placement with `context`'s reasoning-token offset so both subtract dropped reasoning tokens when estimating where a tool result sits in subsequent prompts.

Non-goals: changing `context`'s existing reply calculation, changing `doctor` recommendations, or modifying `sessions` output.

## Plan

- Currently `src/audit.rs:1128-1133` starts a calling request's carried tool results at `caller.input + output` (including reasoning tokens), whereas `src/context.rs:968-969,1405-1408` uses `output - reasoning` (clamped to `>= 0`, or `0` / fallback when reasoning is not counted separately) because harnesses drop reasoning tokens from subsequent prompts.
- Share one small helper (or match `context.rs`'s rule directly) so `audit::outputs` starts a calling request's tool results after `caller.input + retained_reply` (`output - reasoning`, clamped at 0, keeping `output` when `reasoning` is `None` so harnesses that don't separate reasoning stay consistent).
- Check `audit::ASSUMPTIONS` (`src/audit.rs:43-51`) and `docs/semantics.md` so the documented placement rule matches both `audit` and `context`.
- **Verification:** add a synthetic test with a high-reasoning calling request whose subsequent prompt crosses a price boundary (e.g. cache-read vs cache-write or uncached tail), verifying `audit` places the tool output at `caller.input + (output - reasoning)` consistently with `context`, and run `just check`.
