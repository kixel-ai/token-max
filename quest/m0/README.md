# m0: sessions velocity

## Goal

Speed up `token-max sessions` (the `quest usage` hot path) and development
velocity so agent loops spend less CPU and wall time scanning transcript
histories.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan backlog audit): ✅ repurpose `m0`
for `sessions` and development velocity, retiring the completed `0.0.1` first
release Goal and November decision log (preserved in git history; `v0.0.1`
through `v0.1.2` have shipped) (rejected: leave `m0` titled "first release";
delete `m0` and push velocity quests into `m1`). Once the `m0` quests merge,
`m0` completes and unblocks [the brainstorm audit](/quest/m1/audit-brainstorm.md).
