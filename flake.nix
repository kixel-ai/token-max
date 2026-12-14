{
  description = "token-max: recommends cheaper agent settings from your Claude Code, Codex, OpenCode and Antigravity transcripts";

  inputs = {
    # quest's nixpkgs, so every repository's dev shell gets the same C compiler and mbx
    # shares build scripts, proc-macros, and the crates built on them across repositories.
    nixpkgs.follows = "quest/nixpkgs";
    flake-utils.url = "github:numtide/flake-utils";
    # The quest CLI, which serves the quest guide and the skills the stubs in
    # .claude/skills and .agents/skills call. Tracks main; flake.lock pins the
    # revision, so `nix flake update quest` upgrades it.
    quest = {
      url = "github:kixel-ai/quest";
      inputs.flake-utils.follows = "flake-utils";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      quest,
      ...
    }:
    flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ] (
      system:
      let
        pkgs = import nixpkgs { inherit system; };
      in
      {
        # `nix run github:kixel-ai/token-max` builds this from source.
        packages.default = pkgs.rustPlatform.buildRustPackage {
          pname = "token-max";
          version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).package.version;
          src = pkgs.lib.fileset.toSource {
            root = ./.;
            fileset = pkgs.lib.fileset.unions [
              ./build.rs
              ./Cargo.toml
              ./Cargo.lock
              ./src
              ./skills/token-audit/SKILL.md
              ./tests/ssh_windows.rs
            ];
          };
          cargoLock.lockFile = ./Cargo.lock;
          # nixpkgs' Cargo setup hook makes rusqlite link the system SQLite, bundled
          # feature or not, and `zstd-sys` finds libzstd through pkg-config, so the
          # build needs both libraries and pkg-config.
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [ pkgs.sqlite pkgs.zstd ];
          # The commit this build names when `--ssh` cannot run it on another platform, which
          # `build.rs` reads from git elsewhere. A dirty tree has none.
          TOKEN_MAX_REVISION = self.rev or "";
          # CI runs the tests; running the tool should not.
          doCheck = false;
          meta.mainProgram = "token-max";
        };

        packages.quest = quest.packages.${system}.default;

        devShells.default = pkgs.mkShell {
          packages = [
            # mkShell's darwin stdenv sets DEVELOPER_DIR to its Apple SDK, which
            # breaks macOS's /usr/bin/git xcrun shim; the shell's own git wins on PATH.
            pkgs.git
            pkgs.cargo
            pkgs.rustc
            pkgs.clippy
            pkgs.rustfmt
            pkgs.rust-analyzer
            pkgs.just
            pkgs.jq
            # `just prices` fetches the public prices, and `just zero-network` builds its
            # synthetic home with the demo's script and traces the binary on Linux.
            pkgs.curl
            pkgs.python3
            quest.packages.${system}.default
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.strace ]
          ++ pkgs.lib.optional (system == "x86_64-linux") pkgs.mold;
          # GNU ld rejects --threads=1 from the shared x86_64 Cargo configuration.
          env = pkgs.lib.optionalAttrs (system == "x86_64-linux") {
            CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-Clink-arg=-fuse-ld=mold";
          };
          shellHook = quest.lib.mbxShellHook;
        };
      }
    );
}
