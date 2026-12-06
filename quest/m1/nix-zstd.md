# [XS] Build the Nix package with zstd

## Goal

`nix build github:kixel-ai/token-max` succeeds on `main` again, so flakes
that consume `packages.default`, such as kixel-ai/quest's dev shell, can move
their lock past 480ad9b5b2.

## Plan

[kixel-ai/token-max#317](https://github.com/kixel-ai/token-max/pull/317)
added `zstd`. In the Nix build, `zstd-sys` asks pkg-config for `libzstd`,
and `flake.nix` gives the package only `pkgs.sqlite`. Reproduced on
5abd5f99: the build fails in `zstd-sys`'s build script with "Package libzstd
was not found in the pkg-config search path".

Add `pkgs.zstd` to the package's `buildInputs`, and update the comment above
them to cover both libraries. Verify with `nix build .#default` and by
running the built binary's `--version`.

Decided 2026-12-06 (maintainer, /quest-import): don't add `nix build` to
`just check` ✅ (rejected: gating every check on it). It would be a second
cold release build of the crate on every check, outside mbx's cache.
Consumers catch a break when they bump their lock, as kixel-ai/quest did.

## Closes

- [#396](https://github.com/kixel-ai/token-max/issues/396)
