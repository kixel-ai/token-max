# [M] Replace slice.jq and shell pipelines with native token-max audit slice

## Goal

`token-max audit slice <FILE> --lines <ranges> [--ssh HOST]` reads and redacts
transcript line windows natively in Rust (confined to discovered transcript
roots), deleting `src/skill/slice.jq`, `token-max skill filter`, and
`token-audit`'s `jq` dependency and shell/PowerShell quoting boilerplate;
`token-max skill install` and `vibes`' skill card also cover OpenCode and
Antigravity.

## Plan

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit): ✅ full
agent ergonomics set in `m2`, with `audit slice` gating
[trying and promoting `/token-audit`](/quest/m2/try-token-audit.md) (rejected:
defer or keep `jq` pipeline).

Implementation details:

- Add `token-max audit slice <FILE> --lines <ranges> [--ssh HOST]` (accepting
  comma-separated ranges like `120-140,300-310` and reusing `token-max`'s SSH
  transport when `--ssh HOST` is passed).
- Implement `slice.jq`'s redaction rules natively in Rust (typed, unit-tested),
  fixing `slice.jq`'s smart-quote and PowerShell `"C:\dir\"` leaks. This
  supersedes exactly those two `#275` items (`slice.jq` quoting leaks and
  missing PowerShell-over-SSH recipe) in
  [re-review edges](/quest/m2/rereview-edges.md), leaving `audit.rs` fork
  location and `audit.md` cross-file `previous`..`at` ranges there.
- Validate that `<FILE>` resolves inside a discovered transcript root so an
  agent or prompt injection cannot slice arbitrary local files (such as
  `~/.ssh/id_rsa`).
- Delete `src/skill/slice.jq` and `token-max skill filter`.
- Update `skills/token-audit/SKILL.md`: drop `jq` from `compatibility` and set
  `allowed-tools: Bash(token-max skill audit) Bash(token-max audit) Bash(token-max audit *)`
  so the whole installed-`token-max` audit loop runs without per-read
  permission prompts. Keep `npx` entries out of `allowed-tools`, preserving
  [skill re-review's](/quest/m1/rereview/skill.md) security fix (which drops
  `npx` from `allowed-tools` so a hostile checkout's `node_modules/.bin` or
  `.npmrc` cannot run unprompted).
- Simplify `src/skill/audit.md` to instruct `token-max audit slice ...`
  instead of `sed`/`ssh`/`jq`/PowerShell temp-file quoting recipes.
- Extend `token-max skill install` and `vibes`' skill card (`src/skill.rs`) to
  OpenCode and Antigravity profiles (instead of `unreachable!`), and note
  skipped harnesses in `token-max audit`'s `assumptions` when OpenCode or
  Antigravity profiles exist on the host.

## Required

- [Skill re-review fixes](/quest/m1/rereview/skill.md) - edits `SKILL.md`, `audit.md`, and `src/skill.rs`
- [SSH via crabx](/quest/m1/ssh-crabx.md) - settles SSH transport before adding remote slice support
