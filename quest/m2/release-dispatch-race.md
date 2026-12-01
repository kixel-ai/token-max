# [XS] Wait for the dispatched binaries run before watching it

## Goal

The Release workflow's `binaries` job no longer fails when GitHub hasn't
yet listed the pipeline run it just dispatched. A release then needs no
manual rerun of that job.

## Plan

Kept 2026-12-01 (maintainer, /quest-run, at the end of release 0.1.1): ✅ plan
it (rejected: keep rerunning by hand per `docs/releasing.md`).

In 0.1.1's [run 46733139421](https://github.com/kixel-ai/token-max/actions/runs/46733139421),
the step "Run the pipeline now rather than on its daily schedule" in
`.github/workflows/release.yml` posted the dispatch with
`return_run_details=true` and got back a `workflow_run_id`.
`gh run watch "$run"` then got a 404 two seconds later. The pipeline run
existed, built all eight archives, and a rerun of the failed job finished the
release.

Before watching, poll `gh api repos/$GH_REPO/actions/runs/$run` until it
answers. Use a bounded number of tries with a short wait, then fail with a
message naming the run. Any other error fails at once. Update
`docs/releasing.md`'s rerun note to match.
