# [S] Build Kixel Quest main candidates in check.yml with public-windows

## Goal

`.github/workflows/check.yml` builds pushes to `refs/heads/quest-queue/main/candidate`, runs the `main`-pinned `.github/workflows/windows.yml` on the `public-windows` runner in place of hosted `windows-2025` for candidate builds, keeps `Check` as the required aggregate (failing unless the Windows leg actually ran and succeeded when a build is needed), and keeps pull-request, GitHub `merge_group`, and release (`workflow_call`) paths working until cutover.

## Plan

This is step 2 of 2 for [kixel-ai/token-max#445](https://github.com/kixel-ai/token-max/issues/445), building on `.github/workflows/windows.yml` landed on `main` by [Add main-pinned reusable Windows workflow for queue candidates](/quest/m0/candidate-windows-workflow.md) and keeping `source`, `state`, and `check` on hosted `ubuntu-24.04` (matching `kixel-ai/dotfiles`'s `quest/m0/kixel-queue-everywhere.md` and `nixos/modules/ci-public-workflows.nix`).

Implementation details:

- **Trigger and concurrency (`.github/workflows/check.yml`)**:
  - Add `push: branches: [quest-queue/main/candidate]` alongside the existing `pull_request`, `merge_group`, and `workflow_call` triggers.
  - Keep `cancel-in-progress: true` per ref for `pull_request`, and isolate every non-`pull_request` run by commit SHA (`group: check-${{ github.workflow }}-${{ github.event_name == 'pull_request' && github.ref || github.sha }}`) so rerunning an older candidate SHA never replaces or cancels a running or pending newer candidate (matching `.github/workflows/macos.yml`'s rerun isolation).
- **Affected range from the candidate's actual base (`state` job)**:
  - Never rely on `HEAD^2` or numbered queue refs. Set `HEAD=${{ github.event.pull_request.head.sha || github.event.merge_group.head_sha || github.sha }}` and, on `push`, set `BASE=main` so the existing single `gh api "repos/$REPO/compare/$BASE...$HEAD"` three-dot call diffs from `merge_base(main, HEAD)` to `$HEAD` without a second API request.
  - Keep the existing `quest/` and `AGENTS.md`/`CLAUDE.md`/`CONTRIBUTING.md` diff classifier (`length < 300`, checking both `filename` and `previous_filename`), and on `push` also require `length > 0`: a zero-file diff (such as a `moq-bot[bot]` canary push of `main` itself to `quest-queue/main/candidate`) must set `build=true` rather than vacuous `all(...) == true`, without altering `pull_request` or `merge_group` behavior.
- **Windows leg split (`platform` vs `windows`)**:
  - Restrict `platform` with `github.event_name != 'push'` so candidate pushes do not run hosted `windows-2025`, while `pull_request`, `merge_group`, and `workflow_call` (release, which runs both `windows-2025` and `macos-15`) keep their existing behavior unchanged.
  - Add a `windows` job calling `kixel-ai/token-max/.github/workflows/windows.yml@main` (with a `# zizmor: ignore[unpinned-uses]` note that the `public-windows` allowlist admits only `@refs/heads/main`), with `needs: state` and:
    `if: needs.state.outputs.draft == 'false' && needs.state.outputs.build == 'true' && github.event_name == 'push' && github.ref == 'refs/heads/quest-queue/main/candidate'`.
- **Aggregate `Check` job**:
  - `needs: [state, source, platform, windows]` with `if: always()`, requiring `SOURCE == success`.
  - Explicit branch for `EVENT == push`:
    - When `BUILD == true`: require `WINDOWS == success`, `needs.windows.outputs.ran == 'true'` (proving the inner job ran and passed rather than being skipped by an actor-id or ref guard), and `PLATFORM == skipped`.
    - When `BUILD == false` (quest/agent-doc-only candidate): require `WINDOWS == skipped` and `PLATFORM == skipped`, matching `pull_request` and `merge_group` so Markdown-only quest landings do not tie up the single `windows` PC runner.
    - Fail on any other `BUILD` value.
  - On all other events (`pull_request`, `merge_group`, `workflow_call`): require `WINDOWS == skipped` and the existing `PLATFORM` check (`success` when `BUILD == true`, `skipped` when `BUILD == false`).
- **Docs and comments**:
  - Update `.github/workflows/check.yml`'s header comment (currently claiming `No push trigger`), `CONTRIBUTING.md`, and `docs/releasing.md` to document the `quest-queue/main/candidate` trigger, the `public-windows` self-hosted runner exception (noting that `windows.yml` is read from `main`), and that pull requests, GitHub merge groups, and releases keep hosted runners until cutover.

Validation and cross-repo handoff:

- Lint `.github/workflows/check.yml` locally (e.g., `actionlint` and `zizmor` via `nix shell` if available) and run `just check`.
- Confirm `Check` passes on the PR and GitHub merge queue (verifying `platform` still runs hosted `windows-2025` and `windows` is skipped).
- Landing this PR on `main` unblocks `kixel-ai/dotfiles`'s `quest/m0/kixel-queue-token-max.md` ([kixel-ai/dotfiles#896](https://github.com/kixel-ai/dotfiles/pull/896)), which owns the GitHub `public-windows` runner-group update, live PC proof (tests pass, `(Get-Command mbx).Source` and class Rust resolve, PR caller and other-ref push are skipped without reaching the runner), and candidate `Check` canary. Note that the canary must be pushed by `moq-bot[bot]` (actor `186640430`): a manual push by another actor is expected to be skipped by `windows.yml`'s guard and fail `Check`.

## Required

- [Add main-pinned reusable Windows workflow for queue candidates](/quest/m0/candidate-windows-workflow.md) - `windows.yml` must exist on `main` before `check.yml` can statically parse `uses: kixel-ai/token-max/.github/workflows/windows.yml@main`

## Closes

- [#445](https://github.com/kixel-ai/token-max/issues/445)
