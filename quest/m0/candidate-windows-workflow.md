# [XS] Add main-pinned reusable Windows workflow for queue candidates

## Goal

`.github/workflows/windows.yml` exists on `main` as a reusable (`on: workflow_call`) workflow that runs `cargo +stable test --locked` with `RUSTFLAGS: -D warnings` on the `public-windows` self-hosted runner group, gated so only `moq-bot[bot]` pushes to `refs/heads/quest-queue/main/candidate` on `kixel-ai/token-max` can reach the runner.

## Plan

This is step 1 of 2 for [kixel-ai/token-max#445](https://github.com/kixel-ai/token-max/issues/445), following the maintainer's 2026-12-11 decision ([kixel-ai/dotfiles#880](https://github.com/kixel-ai/dotfiles/pull/880)) to keep Windows tests required on `token-max`'s Kixel Quest `main` candidates using the `windows` PC's `public-windows` runner as a scoped exception.

Why this lands in its own PR before editing `check.yml`: GitHub Actions parses and validates `uses: kixel-ai/token-max/.github/workflows/windows.yml@main` statically when `check.yml` starts, even on events where the job's `if:` is false. `windows.yml` must exist on `main` first (matching [kixel-ai/quest#538](https://github.com/kixel-ai/quest/pull/538)), and future edits to `windows.yml` take effect on candidates only after landing on `main`, because the `public-windows` runner group admits only `kixel-ai/token-max/.github/workflows/windows.yml@refs/heads/main` ([kixel-ai/dotfiles#896](https://github.com/kixel-ai/dotfiles/pull/896)).

Implementation details for `.github/workflows/windows.yml`:

- Trigger and permissions:
  - `on: workflow_call` exposing an output `ran` mapped from `${{ jobs.test.outputs.ran }}` so `check.yml`'s aggregate can verify the Windows test job actually executed rather than being skipped.
  - Top-level `permissions: contents: read`.
  - Match `check.yml`'s `env`: `CARGO_INCREMENTAL: "0"` and `CARGO_PROFILE_DEV_DEBUG: "0"`.
- Single `test` job:
  - `runs-on: { group: public-windows, labels: public-windows }` and `timeout-minutes: 20`.
  - `outputs: ran: ${{ steps.done.outputs.ran }}`.
  - Job-level guard:
    `if: github.repository == 'kixel-ai/token-max' && github.event_name == 'push' && github.actor_id == '186640430' && github.ref == 'refs/heads/quest-queue/main/candidate'`
    (`186640430` is `moq-bot[bot]`, the Kixel Quest watcher App, per `gh api users/moq-bot%5Bbot%5D`). Because runner-group allowlists admit a reusable workflow by path and ref regardless of caller, this keeps pull requests (including forks) and pushes to other refs from ever being assigned a runner slot.
  - First step, before any checkout, enforces a case-sensitive ref check in Windows PowerShell (since GitHub Actions `if:` compares strings case-insensitively while ruleset ref patterns are case-sensitive, and the `ci-public` runner account defaults to Windows PowerShell 5.1):
    `if ($env:GITHUB_REF -cne 'refs/heads/quest-queue/main/candidate') { exit 1 }`.
  - Check out the event SHA using `actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1` with `ref: ${{ github.sha }}` and `persist-credentials: false`.
  - Run `cargo +stable test --locked` with `RUSTFLAGS: -D warnings`. Do not run `rustup update` or install toolchains per job: the persistent `public-windows` runner already provides the class's Rust (`CARGO_HOME`/`RUSTUP_HOME`) and `mbx` on `PATH`.
  - Final step (`id: done`) writes `ran=true` to `$env:GITHUB_OUTPUT` (`Add-Content -Path $env:GITHUB_OUTPUT -Value "ran=true"`).

Validation:

- Lint the new workflow YAML locally (e.g., `actionlint` and `zizmor` via `nix shell` if available) and run `just check`.
- Confirm `Check` passes on the PR and GitHub merge queue. Live execution on the `windows` PC happens after `check.yml` wires it up, owned by `kixel-ai/dotfiles` (`quest/m0/kixel-queue-token-max.md`, [kixel-ai/dotfiles#896](https://github.com/kixel-ai/dotfiles/pull/896)).

## Related

- [Build Kixel Quest main candidates in check.yml with public-windows](/quest/m0/candidate-check-workflow.md) - step 2; calls this workflow at `@main` and closes #445
- [kixel-ai/token-max#445](https://github.com/kixel-ai/token-max/issues/445) - part 1 of 2; closed by `candidate-check-workflow.md`
