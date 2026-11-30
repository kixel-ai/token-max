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
  sits near 512K there. A checkpoint alone can't set the baseline, though:
  `/compact` writes one too (one here follows a `USER_INPUT` step), an
  override set in the shell when it fired left no record, and agy 1.5.19
  changed the default for Gemini API-key sessions. Keep a table of the
  unset default per model, sign-in mode (`modelProvider` in
  `settings.json`, or a `GEMINI_API_KEY`) and agy release range, each
  verified with `/context`, as Claude Code's documented default is a
  constant. Use recorded automatic checkpoints only to confirm it. A request
  whose model, sign-in mode or version has no verified entry leaves the
  line advisory.
- A `CHECKPOINT` records no model; the reader already prices it at its
  conversation's model. Each one gives a summary size, and the request after
  it gives the resumed prefix, which together are the replay's calibration
  samples. After each of the 13 checkpoints here, the first resumed request
  read its 8K-15K prefix with no cache read, and the next one read it from
  cache. Price a replayed compaction the same way: its first resumed request
  pays for the prefix uncached. The evidence doesn't carry over to a later
  request whose recorded hit could rest on warming the replacement prefix
  never got, such as a hit after an idle gap or on a prefix another
  conversation warmed. Gemini's implicit cache lifetime is undocumented, so
  price each such request both as a hit and as a miss. Give a verdict only
  where both outcomes agree; otherwise leave the comparison unpriced and
  say why. A model or sign-in mode with no recorded post-compaction
  requests leaves its candidates unpriced.
- No Gemini 4 model in models.dev has a long-context price tier, so the
  saving is cached input that is no longer re-read, against the summaries
  added. The replay already handles tiers if the catalog adds them.
- Transcripts record no agy version, but each CLI run's log,
  `log/cli-<start time>.log` in the profile's root, opens with
  `Language server version: <version>`. This host's 660 logs show 1.5.14 and
  1.5.17. Runs can overlap, and a conversation can be resumed by a newer
  run, so neither start order nor one run per conversation can date a
  request. Find the line a run's log writes when it opens or resumes a
  conversation, and read only that line and the version. Give each request
  the version of the run whose logged open or resume of its conversation
  most recently precedes it. Check whether a T3 instance's
  `antigravity-acp` root keeps the same logs. A request the log events
  can't tie to a run has an unknown version, which holds the line advisory
  with no upgrade advice under the
  [harness upgrade](/docs/reference.md#harness-upgrades) rules. The change
  is offered only when the profile's newest run, the one that will read the
  variable, and every request it affects ran 1.5.15 or later.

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
