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

Found 2026-11-29 by the review of #314. On glibc hosts crabx picks the pipeline's GNU archive
(glibc 2.28) over the musl one, where cargo-dist's installer always put the static musl build, so
the copy `provision` sends to a same-platform destination can now be dynamically linked. crabx
reads `CRABX_INSTALL_DIR` at `crabx install` time (its `launcher.rs`), and `RUN` probes only its
default, `~/.local/bin`.

Agent's choices, for the implementer to revisit:

- Keep copying this exact binary first, since only it is this build. When the copy exits
  `DOES_NOT_RUN` on Linux, download this version's musl archive there, as a cross-platform
  destination does, and let `RUN` run that release on the coordinator's platform too. The stream
  header's fingerprint check stays the last guard, so a development build whose release differs
  still fails, naming the musl target to build.
- Add `${CRABX_INSTALL_DIR:+$CRABX_INSTALL_DIR:}` ahead of `RUN`'s fixed directories.
- Both edit `RUN`, which [SSH stand-ins](/quest/m1/ssh-stand-in.md) rewrites, so build on that.

## Required

- [SSH stand-ins](/quest/m1/ssh-stand-in.md) - rewrites `RUN`'s stand-in selection and the
  download path this builds on
