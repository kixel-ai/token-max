{
  description = "token-max: recommends cheaper agent settings from your Claude Code, Codex, OpenCode and Antigravity transcripts";

  inputs = {
    # quest's nixpkgs, so every repository's dev shell gets the same C compiler and mbx
    # shares build scripts, proc-macros, and the crates built on them across repositories.
    nixpkgs.follows = "quest/nixpkgs";
    quest.url = "github:kixel-ai/quest";
  };

  outputs =
    {
      self,
      nixpkgs,
      quest,
      ...
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];

      # `nix run github:kixel-ai/token-max` builds this from source.
      package =
        pkgs:
        pkgs.rustPlatform.buildRustPackage {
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
          buildInputs = [
            pkgs.sqlite
            pkgs.zstd
          ];
          # The commit this build names when `--ssh` cannot run it on another platform, which
          # `build.rs` reads from git elsewhere. A dirty tree has none.
          TOKEN_MAX_REVISION = self.rev or "";
          # CI runs the tests; running the tool should not.
          doCheck = false;
          meta.mainProgram = "token-max";
        };

      mk = quest.lib.mkFlake {
        inherit self nixpkgs systems;
        perSystem =
          { pkgs, ... }:
          {
            shell.packages = [
              # `just prices` fetches the public prices, and `just zero-network` builds its
              # synthetic home with the demo's script and traces the binary on Linux.
              pkgs.curl
              pkgs.python3
            ]
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.strace ];
          };
      };

    in
    {
      inherit (mk) devShells formatter checks;

      # Quest consumes this package too. Keep it independent of mkFlake and its Rust overlay.
      # If the package needs config or overlays, switch back to an explicit nixpkgs import.
      packages = nixpkgs.lib.genAttrs systems (system: {
        default = package nixpkgs.legacyPackages.${system};
      });
    };
}
