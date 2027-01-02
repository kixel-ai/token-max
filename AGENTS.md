# token-max

A Rust CLI that reads Claude Code, Codex, and Antigravity transcripts and settings and reports measured setting recommendations. See [Reference](docs/reference.md) (full `doctor`, `vibes`, exit-code, and layout spec) and [Replay semantics](docs/semantics.md).

`src/main.rs` -> `src/cli.rs` (`discovery` picks hosts/profiles; `reader::scan` normalizes transcripts/settings; `prices` loads the catalog; `replay::analyze` computes checks; `report`/`doctor`/`vibes` present interactively; `sessions`/`audit` emit machine-readable output).

## Rules

- **`doctor` vs `vibes`:** Every `doctor` line is measured by transcript replay at public API prices (naming held constants and unmeasurable gaps; Kixel's preferences never become a verdict). Unpriced advice belongs in `token-max vibes` with attribution, no verdict, and exit 0. Never guess a cost; mark extrapolated costs `~` with margin of error and assumptions.
- **`doctor` UX:** Interactive only—never shaped by machine-readable commands (`sessions`/`audit`). Show each diff before editing settings, require yes, and never offer an unmeasured change.
- **Privacy & tests:** Never edit a transcript or print/store prompt or reply text. Tests use small checked-in synthetic transcripts, never real sessions.
- **Docs & checks:** Keep `README.md` a decision pitch; per-check behavior and caveats go in `docs/`. Run `just check` (Linux CI); `just test --test cli` focuses CLI tests. When `doctor`'s prompts change, rerun `assets/demo/social.tape` (synthetic home) and `assets/demo/site.py` (real hosts).

## Upstreams & Downstreams

- **Upstreams**: `kixel-ai/crabx` (release pipeline), `kixel-ai/quest`.
- **Downstreams**: `kixel-ai/quest` (`flake.nix`, used by `quest review` / `quest records flush`), `kixel-ai/dotfiles` (private).

Quests: before any work, run `quest context` and follow it, unless this session already holds its rules.
