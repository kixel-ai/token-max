# [S] Resolve Opus 5.6 and Sonnet 5.6 effort, and move Kixel's pick

## Goal

`doctor`'s `Main-session effort` line and the `Main-session default` card
resolve for Claude Opus 5.6 and Sonnet 5.6, and the card's pick is the one
decided below, so it never advises an Opus 5.6 user to move to an older model
by accident.

## Plan

Claude Code 2.1.354 made `claude-opus-5-6` and `claude-sonnet-5-6` the default
Opus and Sonnet models on most plans and providers, at the 5.5 models' prices.

- `claude_model` (`src/effort.rs`) lists neither, so the effort line says the
  model is not in Claude Code's effort table and the card is missing.
- Add both with levels up to `xhigh` and `max`, a `medium` default and no legacy
  user-level `effortLevel`, as the
  [model configuration docs](https://code.claude.com/docs/en/model-config#adjust-effort-level)
  say (archived 2026-12-25). Refresh the check dates in `SOURCES`.
- The docs require Claude Code 2.1.354 for both models. A card that offers one to
  a profile on an older version must recommend the upgrade first, through `Needs`
  in `src/version.rs`.
- A level saved for Opus 5.5 or Sonnet 5.5 doesn't carry over to 5.6. Test that
  a `modelSettings.claude-opus-5-5.effortLevel` leaves Opus 5.6 at its default.
- Land the table and `PICKS` together. With the table alone, every Opus 5.6
  user would be advised to move to Opus 5.5.
- Update the pick in `docs/reference.md` (Main-session default) and the model
  list in `docs/semantics.md`.

Decided 2026-12-27 (maintainer, /quest-run): ✅ Opus 5.6 at medium, with 5.6 at high accepted (rejected: accept Opus 5.5 at medium or high; keep Opus 5.5 at medium).

## Role

- code

## Waiting

- Maintainer: Which Claude Code main-session default should Kixel's `vibes` card pick, now that Opus 5.6 is Claude Code's default at Opus 5.5's price?
  - Opus 5.6 at medium, with 5.6 at high accepted (Recommended) - it costs the same per token, is the new default at that level, and an Opus 5.5 user gets a card suggesting the move
  - Opus 5.6 at medium, with 5.6 at high and Opus 5.5 at medium or high accepted - nobody still on 5.5 is told to move, including Enterprise plans where 5.6 starts off
  - Keep Opus 5.5 at medium - every Opus 5.6 user is advised to move back to the older model
