# [S] Filter sessions by repository on the hosts that ran them

## Goal

`token-max sessions --repo DIR` exports sessions for the repository at `DIR`
locally and over SSH, using the same recorded-or-checkout matching as
`token-max audit`. Session export fields and repository provenance stay the
same.

## Plan

- ✅ Match either the repository recorded in the transcript or a remote in
  the checkout on the host that ran the session. Reuse audit's matcher and
  send the optional filter in the version-matched SSH job. Test a Codex session
  that recorded a fork whose checkout also has the upstream remote, and
  verify the row still exports the recorded fork and its provenance (rejected:
  recorded evidence only). [Maintainer decision](https://github.com/kixel-ai/token-max/pull/344#issuecomment-7290554910)
- ✅ Send canonical keys over SSH only for plain `https://`, `ssh://`,
  `git://`, or scp-style addresses without whitespace. Match other remotes on
  the coordinator. An included-config `vcs` helper with a command-shaped
  address and an `ext::` remote must stay local, while a plain remote still
  reaches SSH (rejected: resolve Git's effective config including includes,
  `/quest-advice`, accept the finding, drop the PR).
  [Maintainer decision](https://github.com/kixel-ai/token-max/pull/344#issuecomment-7291961726)
- ✅ Keep `git+ssh://` and `ssh+git://` coordinator-only (rejected: add both
  alias schemes to the SSH allowlist). Split the selector and its matching work
  from the CLI ergonomics PR (rejected for that PR: simplify the matcher, fix
  the three remaining cases, `/quest-advice`).
  [Maintainer decision](https://github.com/kixel-ai/token-max/pull/344#issuecomment-7293823348)

Resolve these open matching findings from the split:

- Scope relative filesystem remotes to their checkout. Identical unresolved
  names containing whitespace, such as `project mirror.git`, can name
  unrelated mirrors. Recorded relative paths need a known checkout base.
- Match recorded opaque helper values locally when the selected checkout
  explicitly marks the same remote as a helper. Cover a recorded command with
  spaces and a path after its original checkout has been deleted.
- Compare absolute and checkout-relative paths consistently when both point
  through a symlink to the same mirror. Preserve symlink traversal before
  interpreting `..`.
- Keep the matcher simple enough to avoid another series of spelling-specific
  fixes. The review suggested shared Git directory identity plus exact
  sanitized evidence for coordinator-only matching, with canonical plain keys
  for SSH. Check any proposed matcher against the filesystem cases above.
  [Reviewed implementation](https://github.com/kixel-ai/token-max/commit/24b92867a4e7cf569589a7ca3c7cf787866f1d7b)

## Related

- [Audit and privacy re-review findings](/quest/m2/rereview-edges.md) - coordinate shared matcher coverage for `@` in paths and opaque helper values.
