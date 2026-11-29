# [L] Replay Antigravity's compaction threshold

## Goal

`token-max doctor` gives each Antigravity profile, the CLI's and each T3
`antigravity` instance's, a Compaction window line for
`AGY_CLI_AUTO_COMPACT_OVERRIDE`. Like Claude Code's and Codex's lines, it is
replayed on the profile's recorded conversations at Google's API prices and
its verdict weighs cost alone. Its change is a step by hand, since only the
environment holds the setting. The docs stop saying Antigravity has no
compaction setting.

## Plan

Decided 2026-11-29 (maintainer, `/quest-plan` asking which Antigravity and
Gemini settings token-max misses): ✅ full parity for agy (rejected: measured
lines and sources only; release tracking only; drop). The 400K window cap
card that goes beside this line is
[its own quest](/quest/m2/antigravity-vibes.md).

What agy shows (`agy changelog` through 1.5.20, the 1.5.17 binary, and the
maintainer's host):

- `AGY_CLI_AUTO_COMPACT_OVERRIDE` takes a token count (`700000`), a `K` or
  `M` shorthand (`800K`, `0.5M`) or a percentage (`80%`), up to the model's
  context window. From 1.5.15 it applies to every eligible model; before
  that, only to some. `/context` and `/model` show the threshold in force.
- No `settings.json` key sets it, and `--settings` takes only
  `settings.json` keys. A T3 `antigravity` instance can set it in its
  `environment`.
- All 13 `CHECKPOINT` steps on the host (2026-11-29) fired at 518K-593K
  tokens of context, and no `PLANNER_RESPONSE` read more than about 510K. All
  ran on Gemini 4 models with 1,048,576-token windows, so the unset default
  sits near 512K. Treat it as Claude's unset window is treated: each model's
  latest observed automatic compaction. Confirm the default with `/context`
  on a maintainer host, and stay advisory where neither gives one.
- A `CHECKPOINT` records no model; the reader already prices it at its
  conversation's model. Each one gives a summary size, and the request after
  it gives the resumed prefix, which together are the replay's calibration
  samples.
- No Gemini 4 model in models.dev has a long-context price tier, so the
  saving is cached input that is no longer re-read, against the summaries
  added. The replay already handles tiers if the catalog adds them.
- Transcripts record no agy version, so the 1.5.15 gate can't be judged per
  request. The step names the version it needs, and the line follows the
  [harness upgrade](/docs/reference.md#harness-upgrades) rules for an
  unrecorded version: it advises no upgrade and names no command.

Implementation:

- Resolve the override from the environment token-max reads for the CLI, and
  from each T3 instance's `environment`, into the Antigravity profile's
  `compaction` controls. Add Antigravity's trigger to `src/compaction.rs`,
  whose Antigravity arms are `unreachable!` today.
- `Harness::replayed()` in `src/model.rs` also keeps Antigravity out of the
  keepalive replay and the transcript audit. Lift only the compaction
  exclusion: Gemini's implicit cache lifetime is undocumented and has no
  setting, so keepalive has nothing to replay.
- The change is always a step by hand: export the variable in the shell
  that starts agy, or set it in the T3 instance's `environment`.
  `doctor` never edits a shell profile.
- If the walk gains a question on the demo's profiles, rerun
  `assets/demo/walk.tape` and `assets/demo/site.py`.
- Update `docs/reference.md` (Compaction window, Antigravity) and
  `docs/semantics.md#antigravity`.

Test with synthetic transcripts that compact under the default and under an
override, then run `doctor` against this host's 13 real compactions.

## Related

- [Share the readers' plumbing](/quest/m2/harness-plumbing.md) - its shared
  `Profile` constructor waits for this quest's change to Antigravity's
  compaction controls
