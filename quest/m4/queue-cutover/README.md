# Move main queue candidates onto self-hosted runners and Quest land

## Goal

Move `token-max`'s `main` merge-queue candidates onto self-hosted Linux (`public`) and mandatory self-hosted Windows (`public-windows`) workflows so `Quest land` replaces GitHub's merge queue and `.github/workflows/check.yml` drops its `pull_request` and `merge_group` triggers.

## Plan

Settled decisions (from [kixel-ai/token-max#445](https://github.com/kixel-ai/token-max/issues/445), [kixel-ai/token-max#516](https://github.com/kixel-ai/token-max/issues/516), and [kixel-ai/token-max#532](https://github.com/kixel-ai/token-max/issues/532)):

- Windows is mandatory on every protected `quest-queue/main/candidate` push, including docs-only candidates, with the aggregate check requiring both `result == 'success'` and `ran == 'true'`.
- Every required job on a candidate push, including the aggregate, runs on self-hosted runners (`public` for Linux, `public-windows` for Windows) from read-only reusable workflows pinned to `@main`, leaving zero GitHub-hosted jobs on candidate runs.
- Keep pull-request and `merge_group` validation on GitHub-hosted runners until live `moq-bot[bot]` docs-only and code candidates pass and `Quest land` replaces GitHub's merge queue on `main`.
- Keep `workflow_call` in `.github/workflows/check.yml` for `.github/workflows/release.yml`'s `validate` job (`workflow_dispatch` on `main`), whose cross-platform release checks stay on hosted runners.

The work splits into three sequential quests because GitHub's runner-group allowlist requires the reusable Linux workflow to land on `main` and be admitted in `kixel-ai/dotfiles` before `check.yml` can call it, and `check.yml` cannot drop `pull_request` and `merge_group` until `Quest land` replaces GitHub's merge queue on `main`:

1. [Add main-pinned reusable Linux workflow for queue candidates](/quest/m4/queue-cutover/reusable-linux-candidate-workflow.md)
2. [Wire candidate Linux and mandatory Windows checks in check.yml](/quest/m4/queue-cutover/wire-candidate-linux-and-windows.md)
3. [Drop pull_request and merge_group triggers from check.yml](/quest/m4/queue-cutover/drop-pr-and-merge-group-triggers.md)
