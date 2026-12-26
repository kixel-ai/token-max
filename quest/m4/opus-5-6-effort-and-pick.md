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
- Add both with levels up to `xhigh` and `max`, a `medium` default (the 2.1.354
  notes say effort starts at medium) and no legacy user-level `effortLevel`
  (the [model configuration docs](https://code.claude.com/docs/en/model-config#adjust-effort-level)
  say a user file's top-level key is ignored for the 5.5 models "and newer
  models"). Check the levels against the live docs first: the planning run
  could only read a capture older than the release. Refresh the check dates in
  `SOURCES`.
- A level saved for Opus 5.5 or Sonnet 5.5 doesn't carry over to 5.6. Test that
  a `modelSettings.claude-opus-5-5.effortLevel` leaves Opus 5.6 at its default.
- Land the table and `PICKS` together. With the table alone, every Opus 5.6
  user would be advised to move to Opus 5.5.
- Update the pick in `docs/reference.md` (Main-session default) and the model
  list in `docs/semantics.md`.

## Role

- code

## Waiting

- Maintainer: Which Claude Code main-session default should Kixel's `vibes` card pick, now that Opus 5.6 is Claude Code's default at Opus 5.5's price?
  - Opus 5.6 at medium, with 5.6 at high accepted (Recommended) - it costs the same per token, is the new default at that level, and an Opus 5.5 user gets a card suggesting the move
  - Opus 5.6 at medium, with 5.6 at high and Opus 5.5 at medium or high accepted - nobody still on 5.5 is told to move, including Enterprise plans where 5.6 starts off
  - Keep Opus 5.5 at medium - every Opus 5.6 user is advised to move back to the older model

## Related

- [Fast mode and advisor rows](/quest/m4/current-claude-fast-and-advisor.md) - the other checks these models reach
