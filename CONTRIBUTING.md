# Landing

PRs into `main` land by squash through GitHub's merge queue. The required
`Check` job runs on PRs and tests each queue entry against the current
`main`. See [release
preparation](docs/releasing.md#release-preparation) for the checks and when
they run. Merge `main` only when the PR conflicts or the queue refuses its head.

Run local checks and the independent review before requesting landing. GitHub
keeps auto-merge armed across a push by anyone with write access, so disable
it before such a push to a PR that has it, or the queue lands the new head
unreviewed.
Then use `quest merge <pr> --land <full-head-sha>` (no `--squash`: the merge
queue applies its own merge method), which enqueues
the reviewed head, or arms auto-merge bound to it while checks are pending.
Never bypass the required checks or use `--direct`.

Until queue cutover, PRs, GitHub merge groups and releases use GitHub-hosted
runners. Pushes to `quest-queue/main/candidate` also run Check. Only the
Windows tests for those builds use the self-hosted `public-windows` runner,
through `windows.yml` read from `main`.

Workflows use read-only credentials. The exceptions run no repository code:
the `macOS` workflow's report job, which
may write issues after a push to `main`, and the `Binaries` workflow's
publishing job (crabx's pipeline), which attests and uploads archives of
versions crates.io already has. crates.io publication credentials belong
only to the separate protected release path.
