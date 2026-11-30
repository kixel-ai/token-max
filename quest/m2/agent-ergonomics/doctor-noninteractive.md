# [M] Non-interactive doctor controls (--no-interactive, --billing, --diff, --changes-only, --check)

## Goal

Agents and scripts can run `token-max doctor` inside a PTY without blocking on
prompts or raw-mode TUI, supply Claude profile billing answers without PTY
scraping, and inspect exact secret-masked diffs or scoped checks without
dumping `--details`, while keeping `doctor`'s no-`--json` design.

## Plan

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit): ✅ full
agent ergonomics set in `m2`, keeping `AGENTS.md`'s no-`--json`-on-`doctor`
policy (rejected: skip `--diff`; keep `doctor` flags unchanged). Note:
`--no-upgrade-check` is no longer needed because
[zero-network](/quest/m1/zero-network.md) removes `src/upgrade.rs`.

Implementation details:

- Add `--no-interactive` (and honor `CI=true` and `TERM=dumb`) to force
  non-interactive report mode and disable prompts, TUI, and animated stderr
  progress even when stdin/stdout are a PTY. Also fix `src/cli.rs:2522` so
  piped stdin (`< /dev/null`) in a PTY does not emit animated piggy-bank ANSI
  sequences to stderr.
- Add repeatable `--billing [PROFILE=]plan|api` so callers can answer Claude
  profile billing without a TTY, and simplify `assets/demo/site.py` to use
  `--billing` instead of fake PTY prompt scraping.
- Add `--diff` (or `--edits`) to print exact secret-masked JSON/TOML diffs
  (via `doctor::preview`) without `--details`'s ~170 KB evidence dump, so
  agents don't have to guess edits from shorthand `EDITS` summaries.
- Add `--changes-only` (omit `EVERYTHING ELSE`) and `--check <name>` filtering
  on `doctor` to bound agent context usage.
- Update `docs/reference.md` and `doctor --help`.

## Required

- [Zero-network binary](/quest/m1/zero-network.md) - edits `src/cli.rs` doctor flags and startup flow
- [Security hardening](/quest/m1/security-hardening.md) - hardens diff secret masking reused by `--diff`
