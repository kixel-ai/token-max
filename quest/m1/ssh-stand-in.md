# [S] SSH audits run only a stand-in of this build

## Goal

On a destination of another platform, `--ssh` runs a binary there only when it is this build, matched by its wire fingerprint (`wire::build()`) rather than its version, and otherwise fails with the command to fix it, never `token-max there did not start an SSH audit (exit 2)`.

Non-goal: the 0.1.0 release, which [release 0.1](/quest/m1/release-0.1.md) owns.

## Plan

Found 2026-11-28 by kixel-ai/quest#988's agent audit, whose `quest usage --ssh` read of one macOS host failed while another macOS host, running the same Nix build, passed. Planned that day with the maintainer (`/quest-plan`), who confirmed the goal.

Why: `RUN` in `src/ssh.rs` picks a cross-platform stand-in by version: the cached release `$cache/token-max-v$4-$arch-$abi` first, then the first installed `token-max` whose `--version` matches. Every build after a release reports that release's version, so the failing host's v0.0.1 release, cached on 2026-11-18, ran in place of its newer installed build. It predates `sessions --ssh-scan`, so it exited 2 on its arguments before the stream header whose fingerprint check (`header.token_max_scan != local`) would have named the mismatch. Deleting that cached file made the host fall through to its installed build and pass. Every release brings the bug back, for a dev build run against a host holding that release's cache.

Agent's choices, for the implementer to revisit:

- Give `--ssh-scan` builds a way to report their fingerprint before any scan, such as a hidden `--ssh-build` printing `wire::build()`. Have `RUN` take the coordinator's fingerprint and try the cached release, then each installed `token-max`, running the first whose fingerprint matches. A binary too old to answer is skipped, as a wrong one is.
- When none matches, keep the 2026-11-08 decision's behavior: download this version's release when this build is that release, else fail with `BUILD`'s command, now naming each candidate it skipped and its fingerprint.
- Keep the header check as the last guard, and turn an exit before the header from a stand-in into the same error rather than the generic one.

Tests: a cached release of this version with another fingerprint is skipped for an installed build that matches; a binary that cannot report its fingerprint is skipped; no match fails with `BUILD`'s command and the skipped candidates; a release build still downloads and runs its release.
