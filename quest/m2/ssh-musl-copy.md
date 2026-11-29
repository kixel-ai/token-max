# [S] SSH audits fall back to the musl release when a copied glibc build can't run

## Goal

`doctor --ssh` from a glibc build, such as the one crabx's installers put on an Ubuntu host, to
a destination of the same platform that can't run it (Alpine, or glibc older than the build
needs) runs this version's static musl release there instead of failing with `a copy of this
token-max does not run there`.

## Plan

Found 2026-11-29 by the review of
[kixel-ai/token-max#314](https://github.com/kixel-ai/token-max/pull/314), which moved
`/install.sh` to crabx's installers. On glibc hosts crabx picks the pipeline's GNU archive (glibc
2.28) over the musl one, where cargo-dist's installer always put the static musl build, so the
copy that `provision` sends to a same-platform destination can now be dynamically linked.

Agent's choices, for the implementer to revisit:

- Keep copying this exact binary first, since only it is this build. When the copy exits
  `DOES_NOT_RUN` on Linux and this build is a release (its version's musl archive exists),
  download that archive there as a cross-platform destination does, and let the stream header's
  fingerprint check stay the last guard.
- A development build has no release to fall back to, so it keeps today's error, which names the
  musl target to build.

## Related

- [SSH stand-ins](/quest/m1/ssh-stand-in.md) - rewrites `RUN`'s stand-in selection and the
  download path this builds on
