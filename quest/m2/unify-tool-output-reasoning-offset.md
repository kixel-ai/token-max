# [S] Align audit tool-output placement with context reasoning offset

## Goal

Align `token-max audit`'s tool-output span placement with `context`'s reasoning-token offset so both subtract dropped reasoning tokens when estimating where a tool result sits in subsequent prompts.

Non-goals: changing `context`'s existing reply calculation, changing `doctor` recommendations, or modifying `sessions` output.

## Plan

- Currently `src/audit.rs:1128-1133` starts a calling request's carried tool results at `caller.input + output` (including reasoning tokens), whereas `src/context.rs:968-969,1405-1408` computes `Prior.reply` as `u.output? - u.reasoning?` (clamped to `>= 0`, falling back to `0` when either counter is absent — "zero where reasoning is not counted apart") because harnesses drop reasoning tokens from subsequent prompts.
- Share one small helper (or match `context.rs`'s rule directly) so `audit::outputs` starts a calling request's tool results after `caller.input + retained_reply`, using the exact same `output? - reasoning?` with `0` fallback when either counter is `None`, keeping `context.rs` unchanged and guaranteeing identical offsets in both commands.
- Check `audit::ASSUMPTIONS` (`src/audit.rs:43-51`) and `docs/semantics.md` so the documented placement rule matches both `audit` and `context`.
- **Verification:** add synthetic tests covering both a high-reasoning calling request and a request where `reasoning` is `None` (e.g. Claude without separate reasoning counts) whose subsequent prompt crosses a price boundary, verifying `audit` and `context` place the tool output at the same offset in both cases, and run `just check`.
