# [S] Wire candidate Linux and mandatory Windows checks in check.yml

## Goal

Update `.github/workflows/check.yml` so `quest-queue/main/candidate` pushes call `.github/workflows/queue-build.yml@main` with zero GitHub-hosted jobs, run Windows on every candidate push including docs-only ones, and require both `success` and `ran == 'true'` in the self-hosted aggregate check, while keeping PR, `merge_group`, and release hosted paths intact until cutover.

## Plan

This completes [kixel-ai/token-max#516](https://github.com/kixel-ai/token-max/issues/516) once `.github/workflows/queue-build.yml` is on `main` and admitted to the `kixel-ai` `public` runner group.

Changes to `.github/workflows/check.yml`:

- Gate every GitHub-hosted job on `github.event_name != 'push'` so candidate pushes allocate zero hosted runners:
  - `state` (`Plan`): add `if: github.event_name != 'push'`, drop the `EVENT = push` branch along with its `minimum` floor in the compare filter, and keep the `pull_request` and `merge_group` compare logic.
  - `source`: keep `needs: state` and gate with `github.event_name != 'push' && needs.state.outputs.draft == 'false'`.
  - `platform-windows` and `platform-macos`: already exclude `push`.
  - `check` (`Check`): change `if: always()` to `if: always() && github.event_name != 'push'` (preserving draft-PR failure on `pull_request`), drop `windows` from `needs:`, and drop the `push:true` / `push:false` cases so `pull_request`, `merge_group`, and `workflow_dispatch` keep their existing hosted behavior and docs-only shortcut until cutover completes.
- Replace the direct `windows` job (previously gated on `build == 'true'`) with a `candidate` job (`name: Queue`):
  - `if: github.event_name == 'push' && github.ref == 'refs/heads/quest-queue/main/candidate'`
  - `uses: kixel-ai/token-max/.github/workflows/queue-build.yml@main # zizmor: ignore[unpinned-uses]`
  - Because `queue-build.yml@main` invokes `windows.yml@main` unconditionally alongside `source` and validates both `result == 'success'` and `ran == 'true'` inside its self-hosted `check` job, every candidate (including docs-only ones) runs Windows and Linux on self-hosted runners with no hosted jobs.
- Update `.github/workflows/windows.yml`'s header comment (it will be called by `queue-build.yml`, not directly by `Check`), `CONTRIBUTING.md`, and `docs/releasing.md` to describe the self-hosted `public` and `public-windows` candidate checks (including Windows on docs-only candidates) while noting GitHub's merge queue remains active until cutover.

Validation:

- Lint `.github/workflows/check.yml` with `actionlint` and offline `zizmor`, run `just check`, and exercise the hosted `check` shell cases for `pull_request`, `merge_group`, and `workflow_dispatch`.
- Verify live on GitHub (keep GitHub's merge queue until both pass):
  - One docs-only candidate and one code candidate pushed by `moq-bot[bot]` to `refs/heads/quest-queue/main/candidate` each report success for `Queue / Source`, `Queue / Windows / Tests (windows)`, and `Queue / Check` on the same SHA, with zero GitHub-hosted jobs in the run.
  - A pull request and a push to any non-candidate ref reach neither the `public` nor `public-windows` runner group.

## Waiting

- kixel-ai/dotfiles: admit `token-max/.github/workflows/queue-build.yml@refs/heads/main` to `public.kixel-ai` in `nixos/modules/ci-public-workflows.nix` and deploy the runner allowlist; verify `nixos/modules/ci-public-workflows.nix` on `kixel-ai/dotfiles` `main` lists `token-max/.github/workflows/queue-build.yml@refs/heads/main` under `public.kixel-ai` and confirm live runner-group deployment via `repo-settings check` (or `gh api orgs/kixel-ai/actions/runner-groups` with `admin:org`) / rollout confirmation on [#516](https://github.com/kixel-ai/token-max/issues/516)

## Required

- [Add main-pinned reusable Linux workflow for queue candidates](/quest/m4/queue-cutover/reusable-linux-candidate-workflow.md) - must exist on `main` before runner-group admission and caller wiring

## Closes

- [#516](https://github.com/kixel-ai/token-max/issues/516) - require Windows on docs-only candidates and move candidate Linux jobs to self-hosted runners
