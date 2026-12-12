# token-max

A Rust CLI that reads this host's Claude Code, Codex, OpenCode and Antigravity transcripts and settings and tells a person which settings to change, showing measured evidence instead of asserted advice.

`src/main.rs` enters `src/cli.rs`, which picks hosts and profiles through `discovery`; `reader::scan` normalizes transcripts and settings, `prices` loads the catalog, and `replay::analyze` computes the checks. `report`, `doctor`, and `vibes` present them; `sessions` and `audit` emit machine-readable output. See [Reference](docs/reference.md) and [Replay semantics](docs/semantics.md).

## doctor and vibes

- Every `doctor` line is measured: replayed from the user's transcripts at public API prices, naming what the replay holds constant and what it couldn't measure. Kixel's preferences never become a verdict.
- Advice the transcripts can't price (a provider's guidance, Kixel's picks, a guessed saving) goes in `token-max vibes` as a card naming whose advice it is, with no verdict and no effect on an exit code.
- Say plainly when a cost can't be measured; never hide the setting or guess a number. A cost measured on only some requests is extrapolated, marked `~` with its margin of error, and states that it assumes the unpriced requests resemble the priced ones.
- Recommend the cheaper value outright for a setting that changes only the bill. For one that trades cost for capability (a tool, skill, or MCP server), show its cost and use count: never used means turn it off (red, exit 1); over `--max-cost-per-use` (default $1) per use means an advisory to turn it off (yellow, exit 0); otherwise keep it (green).
- Show every setting and feature on its own line naming the setting that changes it, optionally under `--details`. Changes of one kind and reason, and the rest of one kind of feature or one setting across profiles, share a section row with each member's line under `--details`.
- `doctor` is the interactive command people run: it offers each recommendation, edits a settings file only after showing the change and getting a yes, never offers an unmeasured change, and ends by asking whether to show `vibes` from the same scan. `vibes` uses the same cards and confirm, offering an edit where its advice names the settings and showing the rest without asking.
- Machine-readable output for other tools lives in other commands and never shapes `doctor`.

## Rules

- Never edit a transcript, and never print or keep prompt or reply text.
- The README is for someone deciding whether to run the tool; per-check behavior and caveats go in `docs/`.
- Tests use small synthetic transcripts checked into the repository, never real sessions.
- Make a deliberate lint exception with `#[expect(lint, reason = "...")]`.
- `just check` runs the Linux CI checks; `just test --test cli` focuses a test run.
- When doctor's questions change, rerun `assets/demo/social.tape` with the synthetic demo home and `assets/demo/site.py` on the maintainer's real hosts. The regular checks run neither.

## Upstreams & Downstreams

- **Upstreams**: `kixel-ai/crabx` (release pipeline) and `kixel-ai/quest`.
- **Downstreams**: `kixel-ai/quest` (`flake.nix`, used by `quest usage`, `quest implementer`, and `quest records sender`) and `kixel-ai/dotfiles` (private; host installs).

Quests: before any work, run `quest context` and follow it, unless this session already holds its rules.
