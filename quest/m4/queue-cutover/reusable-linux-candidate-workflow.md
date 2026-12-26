# [S] Add main-pinned reusable Linux workflow for queue candidates

## Goal

Land `.github/workflows/queue-build.yml` on `main` as a read-only reusable workflow (`on: workflow_call`) that runs `token-max`'s Linux candidate checks, invokes `windows.yml@main` on every candidate push, and runs the candidate aggregate check on the `kixel-ai` `public` runner group, guarded to `moq-bot[bot]` pushes on `refs/heads/quest-queue/main/candidate`. Publish the exact workflow path and final `<caller> / <callee>` check name so `kixel-ai/dotfiles` can admit it to the `public` runner group.

## Plan

Because runner-group workflow restrictions match a reusable workflow at `@refs/heads/main`, `.github/workflows/queue-build.yml` must land on `main` and be admitted in `kixel-ai/dotfiles` (`nixos/modules/ci-public-workflows.nix`) before `.github/workflows/check.yml` can call it. Naming the file `queue-build.yml` matches the existing `public.kixel-ai` allowlist entries across `kixel-ai`.

Workflow structure (`.github/workflows/queue-build.yml`):

- Trigger and permissions:
  - `on: workflow_call:` with no untrusted caller inputs.
  - Top-level `permissions: contents: read`.
  - Match `.github/workflows/check.yml`'s `env`: `CARGO_INCREMENTAL: "0"` and `CARGO_PROFILE_DEV_DEBUG: "0"`.
- Security guards (mirroring `.github/workflows/windows.yml`'s `test` job):
  - Every job in `queue-build.yml` enforces:
    `github.repository == 'kixel-ai/token-max' && github.event_name == 'push' && !github.event.deleted && github.actor_id == '186640430' && github.ref == 'refs/heads/quest-queue/main/candidate'` (`186640430` is `moq-bot[bot]`), so pull requests, forks, and pushes to other refs never receive a self-hosted runner slot. Keeping the full guard (including `actor_id`) on the self-hosted `check` job matches `#516`'s runner-allocation requirement, while `Quest land`'s `quest land` check prevents non-bot merges to `main`.
  - Every Linux job's first step, before any checkout, rechecks the ref case-sensitively (`test "$GITHUB_REF" = refs/heads/quest-queue/main/candidate`), because GitHub Actions `if:` compares strings case-insensitively while ruleset ref patterns are case-sensitive.
- Jobs:
  1. `source` (`name: Source`, `runs-on: [self-hosted, public]`, `timeout-minutes: 20`, `outputs: ran: ${{ steps.done.outputs.ran }}`):
     - Verify `runs-on: [self-hosted, public]` against `kixel-ai`'s `public` runner registration (sibling repos note that `group: public` alone can stall scheduling where `[self-hosted, public]` routes cleanly).
     - Exact-ref guard step, then `actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1` with `ref: ${{ github.sha }}` and `persist-credentials: false`.
     - Classify `main...$GITHUB_SHA` inline with `gh api "repos/$REPO/compare/main...$GITHUB_SHA"` using `.github/workflows/check.yml`'s `state` job rule (`length >= 1 && length < 300`, matching both `.filename` and `.previous_filename` against `^(quest/|(AGENTS|CLAUDE|CONTRIBUTING)\.md$)`), so an empty canary diff still runs a full build.
     - Run `quest check` when `build=false`, or `nix develop --command quest gate just check` (with `QUEST_GATE_PRIORITY=1`) when `build=true`, using the persistent `public` runner's Nix, `mbx`, and `quest` without `cachix/install-nix-action` (check whether `mbx setup --yes` is needed on the `public` slot).
     - Preserve `just zero-network` on the merge gate: `justfile`'s `check` recipe currently skips `zero-network` whenever `sudo -n true` fails, which would silently drop the no-network check on a persistent `public` slot without passwordless `sudo` once PR/`merge_group` runs are removed. Confirm how `zero-network` runs on the `public` slot (for example, switching `just zero-network` to an unprivileged user+network namespace via `unshare -Urn` if the `public` guest permits user namespaces, or an equivalent non-`sudo` isolation path), and have the code-candidate path fail loudly if `zero-network` is skipped instead of passing.
     - Final step (`id: done`) writes `ran=true` to `$GITHUB_OUTPUT`.
  2. `windows` (`name: Windows`, guarded by the same candidate `if:`, with no `needs:` and not gated on `build == 'true'`):
     - Calls `kixel-ai/token-max/.github/workflows/windows.yml@main # zizmor: ignore[unpinned-uses]` on every candidate push, including docs-only ones, in parallel with `source`.
     - Calling `windows.yml@main` from inside `queue-build.yml@main` removes forgeable `workflow_call` inputs and keeps aggregate edits pinned to `main` (review of `.github/workflows/check.yml` edits remains what protects the caller itself).
  3. `check` (`name: Check`, `needs: [source, windows]`, `if: always() && <same candidate guard>`, `runs-on: [self-hosted, public]`, `timeout-minutes: 5`):
     - Exact-ref guard step, then fail unless `needs.source.result == 'success'`, `needs.source.outputs.ran == 'true'`, `needs.windows.result == 'success'`, and `needs.windows.outputs.ran == 'true'`.

Coordination and validation:

- With `check.yml`'s caller job named `Queue`, GitHub reports `Queue / Source`, `Queue / Windows / Tests (windows)`, and the aggregate `Queue / Check` (matching `kixel-ai`'s `<caller> / <callee>` convention).
- Lint `.github/workflows/queue-build.yml` with `actionlint` and offline `zizmor`, run `just check`, and confirm `Check` passes on the PR and GitHub merge queue.
- Once landed on `main`, comment on [kixel-ai/token-max#516](https://github.com/kixel-ai/token-max/issues/516) with the exact workflow path (`kixel-ai/token-max/.github/workflows/queue-build.yml@refs/heads/main`) and final check name (`Queue / Check`) for runner-group admission in `kixel-ai/dotfiles`.

## Related

- [#516](https://github.com/kixel-ai/token-max/issues/516) - step 1 of 2; closed by `wire-candidate-linux-and-windows.md`
- [Wire candidate Linux and mandatory Windows checks in check.yml](/quest/m4/queue-cutover/wire-candidate-linux-and-windows.md) - calls this workflow at `@main` once admitted
