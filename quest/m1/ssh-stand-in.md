# [S] SSH audits run only a stand-in of this build

## Goal

On a destination of another platform, `--ssh` runs a binary there only when it is this build, matched by a fingerprint of its analyzer rather than its version, and otherwise fails with the command to fix it, never `token-max there did not start an SSH audit (exit 2)`.

Non-goal: the 0.1.0 release, which [release 0.1](/quest/m1/release-0.1.md) owns.

## Plan

Found 2026-11-28 by kixel-ai/quest#988's agent audit, whose `quest usage --ssh` read of one macOS host failed while another macOS host, running the same Nix build, passed. Planned that day with the maintainer (`/quest-plan`), who confirmed the goal.

Why: `RUN` in `src/ssh.rs` picks a cross-platform stand-in by version: the cached release `$cache/token-max-v$4-$arch-$abi` first, then the first installed `token-max` whose `--version` matches. Every build after a release reports that release's version, so the failing host's v0.0.1 release, cached on 2026-11-18, ran in place of its newer installed build. It predates `sessions --ssh-scan`, so it exited 2 on its arguments before the stream header whose fingerprint check (`header.token_max_scan != local`) would have named the mismatch. Deleting that cached file made the host fall through to its installed build and pass. Every release brings the bug back, for a dev build run against a host holding that release's cache.

Agent's choices, for the implementer to revisit:

- Select by a platform-independent fingerprint of the analyzer: every source file, the original manifest (`Cargo.toml.orig` in a packaged crate, since `cargo package` rewrites `Cargo.toml`, else `Cargo.toml`), and `Cargo.lock`, hashed at build time as `build.rs` hashes the wire files today. The wire fingerprint covers only what crosses the stream, so [kixel-ai/token-max#302](https://github.com/kixel-ai/token-max/pull/302) changed replays under an unchanged one. Keep `wire::IDENTITY` for the stream's compatibility check.
- Give `--ssh-scan` builds a way to report that fingerprint before any scan, such as a hidden `--ssh-build`. Have `RUN` take the coordinator's and try the cached release, then each installed `token-max`, running the first that matches. A binary too old to answer is skipped, as a wrong one is.
- When none matches, keep the 2026-11-08 decision's behavior: download this version's release when this build is that release, else fail with a runnable install command pinned to this build's source revision, embedded at build time (the git commit, or the flake's `self.rev` under Nix), in place of `BUILD`'s `<commit>` placeholder, naming each candidate it skipped. Since a build cannot know whether its commit was pushed, the error also says to copy a checkout of that commit to the destination and run `cargo install --locked --path .` from its root there. A build with no clean revision says so and names no command that would install another build.
- Keep the header check as the last guard, and turn an exit before the header from a stand-in into the same error rather than the generic one.

Tests: a cached release of this version with another fingerprint is skipped for an installed build that matches; a binary that cannot report its fingerprint is skipped; two builds with the same wire fingerprint but different analyzer sources or `Cargo.toml` do not match; a crates.io build and a checkout build of the same release match; no match fails with a command naming this build's revision and the skipped candidates; a release build still downloads and runs its release.
