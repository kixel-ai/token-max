# [XS] Drop pull_request and merge_group triggers from check.yml

## Goal

Remove the `pull_request` and `merge_group` triggers and PR/merge-queue-only jobs from `.github/workflows/check.yml` once `Quest land` replaces GitHub's merge queue on `main`, so CI runs only on `quest-queue/main/candidate` pushes (self-hosted) and `workflow_call` from `.github/workflows/release.yml` (hosted release validation).

## Plan

Once `Quest land` is live on `main` and both docs-only and code candidates pass on self-hosted runners, PR and GitHub `merge_group` runs are redundant and conflict with the org's no-PR-CI standard ([kixel-ai/token-max#532](https://github.com/kixel-ai/token-max/issues/532)).

Changes to `.github/workflows/check.yml`:

- Under `on:`, remove `pull_request` and `merge_group`. Keep:
  - `push: branches: [quest-queue/main/candidate]` for `Quest land` candidates.
  - `workflow_call:` because `.github/workflows/release.yml`'s `validate` job calls `uses: ./.github/workflows/check.yml` under `workflow_dispatch` on `main` before tagging and publishing to crates.io.
- Simplify `concurrency:` to `group: check-${{ github.workflow }}-${{ github.sha }}` (dropping the `github.event_name == 'pull_request'` branch).
- Remove PR/merge-group-only jobs and logic:
  - Delete `state` (`Plan`): neither candidate pushes nor releases read PR draft state or skip builds by diff in `check.yml`.
  - Delete the hosted `check` aggregate: candidate pushes use `Queue / Check` inside `queue-build.yml@main`, and `release.yml`'s `validate` job automatically fails if any called release job fails.
- Preserve hosted release validation for `workflow_call` (`workflow_dispatch`):
  - Gate `source` (`ubuntu-24.04`, running full `nix develop --command quest gate just check`), `platform-windows` (`windows-2025`), and `platform-macos` (`macos-15`) strictly on `if: github.event_name == 'workflow_dispatch'` with no `needs: state`. Because `windows.yml` admits only `moq-bot[bot]` candidate pushes and public release builds stay on GitHub-hosted runners, `release.yml`'s `validate` still requires these three hosted jobs; with `pull_request` and `merge_group` removed and `token-max` in `OWN_QUEUE`, they stay outside merge-gate audits.
- Update `.github/workflows/check.yml`'s header comments, `.github/workflows/macos.yml`'s header comment (which currently references pull requests, the merge queue, and the merge queue's bot pushing to `main`), `CONTRIBUTING.md`, and `docs/releasing.md` to reflect `Quest land`, no PR CI, and `workflow_call`-only hosted release validation.

Validation:

- Lint `.github/workflows/check.yml` with `actionlint` and offline `zizmor`, and run `just check`.
- Confirm the PR lands through `Quest land` via `Queue / Check` on `quest-queue/main/candidate`, and verify that opening or pushing to a PR after landing triggers no `Check` workflow run while `release.yml`'s `validate` still calls `check.yml` cleanly.

## Waiting

- kixel-ai/dotfiles: switch `kixel-ai/token-max` `main` ruleset (`26764302`) from GitHub's `merge_queue` to `Quest land` (add `candidateChecks = [ "Queue / Check (from app 15368)" ]` in `nixos/modules/quest-land.nix`, move `('kixel-ai/token-max', 'check.yml')` out of `GITHUB_QUEUE_WORKFLOWS` into `OWN_QUEUE` in `py/dotfiles/cli/repo_settings.py`, and apply); verify via `gh api repos/kixel-ai/token-max/rules/branches/main` showing no `merge_queue` rule, `required_status_checks` requiring `quest land` and `Queue / Check`, and the legacy `Check` context absent, plus a live `Quest land` landing on `main`

## Required

- [Wire candidate Linux and mandatory Windows checks in check.yml](/quest/m4/queue-cutover/wire-candidate-linux-and-windows.md) - self-hosted Linux and mandatory Windows candidate checks must pass live before cutting over `main`

## Closes

- [#532](https://github.com/kixel-ai/token-max/issues/532) - remove `pull_request` and `merge_group` triggers from `.github/workflows/check.yml`
