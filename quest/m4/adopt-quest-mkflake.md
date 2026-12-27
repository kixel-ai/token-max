# [S] Adopt quest.lib.mkFlake and nixpkgs.legacyPackages

## Goal

Migrate `flake.nix` onto `quest.lib.mkFlake` to drop hand-rolled `flake-utils`
boilerplate and gain `treefmt` and `checks.quest`, while keeping
`packages.default` evaluated on `nixpkgs.legacyPackages.${system}` so
downstream consumers do not pay a redundant `import nixpkgs` or `rust-overlay`
evaluation.

## Plan

- **Preserve `nixpkgs.legacyPackages` for `packages.default` (`#528`)**:
  `flake.nix:27` currently calls `import nixpkgs { inherit system; }` with no
  `config` or `overlays`, forcing a redundant `nixpkgs` evaluation for
  downstream consumers (`kixel-ai/quest`, `kixel-ai/dotfiles`
  `dotfiles-tools`). The pinned `quest` input (`flake.lock:65-75`, rev
  `3347622ae0b526db176ec2d750a7fe9b7d7f10f6`) already ships `nix/mk-flake.nix`,
  whose per-system `pkgs` (`nix/mk-flake.nix:88-93`) calls
  `import nixpkgs { inherit system; overlays = [ (import rust-overlay) ]; }`
  whenever `Cargo.toml` exists.
  - Settled design: do not put `packages.default` inside `mkFlake`'s
    `perSystem`. Build `packages.${system}.default` directly from
    `nixpkgs.legacyPackages.${system}` (via `nixpkgs.lib.genAttrs systems`)
    outside `mkFlake`, and expose outputs lazily (for example,
    `let mk = quest.lib.mkFlake { ... }; in { inherit (mk) devShells formatter checks; packages = ...; }`)
    rather than `(quest.lib.mkFlake { ... }) // { packages = ...; }`. A top-level
    `//` forces `mk` to WHNF even when only `packages` is accessed; binding
    `packages` separately keeps it completely lazy with respect to `mk`,
    `rust-overlay`, and `import nixpkgs`.
  - Document in `flake.nix` that `nixpkgs.legacyPackages.${system}` relies on
    passing no `config` or `overlays`; any future change needing either must
    switch back to an explicit `import nixpkgs`.
  - Verify with `nix eval` and cold/warm timing (before vs. after) that
    evaluating `packages.${system}.default` does not force `rust-overlay` or a
    second `nixpkgs` instantiation, and compare the resolved `rustPlatform`,
    `sqlite`, `zstd`, and `pkg-config` derivations.

- **Downstream `kixel-ai/quest` cycle and `flake-utils` removal**:
  `kixel-ai/quest/flake.nix:25-31` imports `token-max` with
  `inputs.flake-utils.follows = "flake-utils"` and `inputs.quest.follows = ""`.
  - Keeping `packages` lazy with respect to `mk` also avoids a circular or
    missing-`quest` failure when `kixel-ai/quest` evaluates
    `inputs.token-max.packages.${system}.default` with `inputs.quest.follows = ""`.
    Verify `nix eval` and `nix build` of `packages.default` against a
    `kixel-ai/quest`-shaped consumer flake.
  - Remove the `flake-utils` input from `flake.nix` and update `flake.lock`
    once `flake-utils.lib.eachSystem` is replaced.
  - After this quest merges, file a follow-up in `kixel-ai/quest` to drop the
    now-unused `token-max.inputs.flake-utils.follows`.

- **DevShell parity, Rust toolchain, and checks**:
  - Keep `curl`, `python3`, and Linux-only `strace`
    (`pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.strace ]`) in
    `perSystem`'s `shell.packages`. `mkFlake` already supplies `git`, `just`,
    `jq`, `treefmt`, lint tools (including `actionlint` and `zizmor` for
    `.github/`), and `quest.lib.mbxShellHook`. Do not add `packages.quest` (it
    was removed in `#491` and CI installs Quest directly since `#531`).
  - `Cargo.toml:5` declares `rust-version = "1.99"` with no
    `rust-toolchain.toml`, so `mkFlake` provides `rust-overlay`'s latest stable
    minimal toolchain (`rustfmt`, `clippy`, `rust-src`, `rust-analyzer`,
    `llvm-tools`) plus its default `rust.tools` (`cargo-nextest`, `cargo-deny`,
    `cargo-shear`, `cargo-sort`). Accept the generated `checks.quest`,
    `formatter` (`treefmt`), and default shell tools unless a conflict appears
    with `just check` or CI; verify `rustc --version` meets `1.99` and check
    `cargo`/mbx `PATH` ordering.
  - Validate across all three supported systems (`x86_64-linux`,
    `aarch64-linux`, `aarch64-darwin`): `nix build .#default`,
    `nix flake check` (including `checks.quest` and `formatter`), and
    `nix develop --command just check` (including the Linux `zero-network`
    path).

## Closes

- [kixel-ai/token-max#529](https://github.com/kixel-ai/token-max/issues/529) - adopt `quest.lib.mkFlake` and drop `flake-utils` boilerplate
- [kixel-ai/token-max#528](https://github.com/kixel-ai/token-max/issues/528) - keep `packages.default` on `nixpkgs.legacyPackages` instead of `import nixpkgs`
