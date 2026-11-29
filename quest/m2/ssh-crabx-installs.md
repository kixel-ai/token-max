# [S] SSH audits find what crabx's installers put on a destination

## Goal

`doctor --ssh` handles the installs crabx's installers make, which replaced cargo-dist's in
[kixel-ai/token-max#314](https://github.com/kixel-ai/token-max/pull/314):

- from a glibc build, such as the one crabx installs on an Ubuntu host, to a destination of the
  same platform that can't run it (Alpine, or glibc older than the build needs), it runs this
  version's static musl release there instead of failing with `a copy of this token-max does not
  run there`;
- on a destination of another platform, it also looks for an installed `token-max` in
  `CRABX_INSTALL_DIR` when the destination's non-interactive shell sets it.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ keep this in m2 (rejected: move to m1 so 0.1.0
waits for it; drop it). #314 landed with both review findings accepted for this quest.

Found 2026-11-29 by the review of #314. On glibc hosts crabx picks the pipeline's GNU archive
(glibc 2.28) over the musl one, where cargo-dist's installer always put the static musl build, so
the copy `provision` sends to a same-platform destination can now be dynamically linked. crabx
reads `CRABX_INSTALL_DIR` at `crabx install` time (its `launcher.rs`), and `RUN` probes only its
default, `~/.local/bin`.

Agent's choices, for the implementer to revisit:

- Keep copying this exact binary first, since only it is this build. When the copy exits
  `DOES_NOT_RUN` on Linux, download this version's musl archive there, as a cross-platform
  destination does, and let `RUN` run that release on the coordinator's platform too, but only
  when its `--ssh-build` analyzer fingerprint matches, as `RUN`'s `try` already requires on
  another platform (the wire header alone can match a build with different analysis). A
  development build whose release differs keeps today's error, naming the musl target to build.
- Add `${CRABX_INSTALL_DIR:+$CRABX_INSTALL_DIR:}` ahead of `RUN`'s fixed directories.
- Both build on `RUN`'s fingerprint-based stand-in selection, which landed in
  [kixel-ai/token-max#312](https://github.com/kixel-ai/token-max/pull/312).
