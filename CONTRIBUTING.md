# Landing

PRs into `main` land by squash through GitHub's merge queue, which tests
each entry against the current `main` with the required `Check` job
(`just check` in the Nix dev shell, plus the Windows tests, or only
`quest check` when nothing outside `quest/` and the agent docs changed). The
macOS tests run after pushes to `main` and file an issue when they fail; a
newer push replaces a pending run, so an intermediate merge may go untested. A
branch only behind `main` needs no merge; merge `main` only when the PR
conflicts or the queue refuses its head.

Run local checks and the independent review before requesting landing. GitHub
keeps auto-merge armed across a push by anyone with write access, so disable
it before such a push to a PR that has it, or the queue lands the new head
unreviewed.
Then use `quest merge <pr> --land <full-head-sha>` (the queue applies its own
squash, so `quest merge` refuses `--squash`), which enqueues
the reviewed head, or arms auto-merge bound to it while checks are pending.
Never bypass the required checks or use `--direct`.

Workflows use read-only credentials and GitHub-hosted runners. The
exceptions run no repository code: the `macOS` workflow's report job, which
may write issues after a push to `main`, and the `Binaries` workflow's
publishing job (crabx's pipeline), which attests and uploads archives of
versions crates.io already has. crates.io publication credentials belong
only to the separate protected release path.
