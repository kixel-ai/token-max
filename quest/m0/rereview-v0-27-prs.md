# [M] Re-review PRs merged under quest v0.27.0-v0.29.0

## Goal

Re-review non-bot PRs merged in `kixel-ai/token-max` while `quest` ran the flat `0/1/2`
risk-tier review policy (commit `556d816002` / `v0.27.0` through `v0.29.0`,
before `v0.30.0`'s 7-rung `(size + risk)` reviewer ladder from
https://github.com/kixel-ai/quest/pull/957), triage any real bugs still present
on `main`, and fix straightforward ones or file follow-up quests (linking the
originating PR under `## Plan` and recording `## Caused by` in every merged
fixing PR's body).

Under `quest` `v0.27.0`–`v0.29.0`, PRs were under-reviewed relative to the
`v0.30.0` ladder in four ways:

1. `low` PRs received zero local review (`passed with no local reviewer`)
   instead of Sol (`medium`/`high`/`xhigh`, or Sol + Opus on `L`/`XL`).
2. `XS` and `S` `medium` PRs ran `sol("low")` / `sol("medium")` instead of
   `sol("high")` / `sol("xhigh")`.
3. `M`, `L`, and `XL` `medium` PRs ran only 1 seat (Sol alone) instead of 2
   seats (Sol `xhigh` + Opus `medium`/`high`).
4. `XS`, `S`, and `M` `high` PRs ran Sol below `xhigh` (`low`/`medium`/`high`).

Non-goals: re-reviewing `moq-bot` pin bumps, pure `quest/` plan deletions, or
diffs already superseded or reverted on `main`.

## Plan

Decided 2026-11-27 (maintainer): file re-review quests across active Quest
repositories scoped by the `quest` versions used during the `0/1/2` window.

Repository window:

- `quest` versions observed in `kixel-ai/token-max`: `556d816002` (#245), `v0.27.0` (#249), `v0.28.0` (#276), `v0.28.1` (#277), `v0.29.0` (#301).
- Sole lower bound: PR #245 (`556d816002` flat-policy pin, merged 2026-11-25T07:44Z).
- Upper bound: PR #306 (`chore: bump quest to v0.30.0`, merged 2026-11-27T23:02Z, ten minutes after `v0.30.0` was released at 22:53Z), closed as of 2026-11-29. The last non-bot PR merged before it is #303; the next non-bot PRs, #309 and #310, merged on 2026-11-28 after the `v0.31.0` pin (#308), so step 1 only confirms from their recorded runs that they ran the new ladder.
- Volume at the upper bound: 57 non-bot PRs merged between #245 and #306 (52 of them since the `v0.27.0` pin, #249), counting merges between #245 and #249 such as #218 and #237.
- Known `passed with no local reviewer` PRs include #206, #267, #281, #287, #289.
- Open at the cutover and still on the audit list through merge: #312, #313, #314, #315 (checked 2026-11-29).
- Target ladder: `v0.30.0`'s rungs below, as the maintainer decided on 2026-11-27. `v0.31.1` (2026-11-29) replaced them with the `XXS`-`XXL` levels in `quest review --help` (`v0.31.0` still used the numbered rungs); do not retarget to those without the maintainer.
- Reviewer hosts (2026-11-29): `mini`, `desktop`, `nixos`, and `fedora` all run `quest` `ef75749` (`v0.31.1`), above `v0.30.0`. `kixtop` was unreachable. Reviews it recorded are classified by the models and efforts they record, not by its binary, so it does not block this audit.

Steps:

1. Enumerate every non-bot PR merged in `kixel-ai/token-max` starting at
   PR #245 (`556d816002` flat-policy pin) and continuing through `chore: bump quest to v0.30.0` (#306) (classifying PRs near both transitions, including #309 and #310, by their recorded review runs). Also record every open PR carrying reviews from any in-scope flat-policy pin (`556d816002` or `v0.27.0`–`v0.29.0`) and keep it on the audit list through merge until recorded reviews verified to cover the merged diff satisfy every required seat and effort of its final `v0.30.0` rung.
2. For each enumerated PR, apply `v0.30.0`'s risk rules to its merged diff
   (including the rule that any change adding or editing lines under `quest/`
   is at least `medium`, even if historically classified `low` before
   `v0.28.1`) to determine its target `v0.30.0` `(size, risk)` rung:
   - Rung 0 (`XS low`): Sol `medium` (or fallback Opus `medium`)
   - Rung 1 (`XS med`, `S low`): Sol `high` (or fallback Opus `medium`)
   - Rung 2 (`XS high`, `S med`, `M low`): Sol `xhigh` (or fallback Opus `high`)
   - Rung 3 (`S high`, `M med`, `L low`): Sol `xhigh` + Opus `medium`
   - Rung 4 (`M high`, `L med`, `XL low`): Sol `xhigh` + Opus `high`
   - Rung 5 (`L high`, `XL med`): Sol `xhigh` + Opus `high`
   - Rung 6 (`XL high`): Sol `xhigh` + Opus `xhigh`

   Inspect the PR's `quest review` commit statuses, `## Review` body record,
   and Kixel Quest review runs, using each run's recorded base and head to
   credit only runs that covered the merged diff (or an identical diff).
   Exclude only `moq-bot` pin bumps, pure `quest/` plan deletions (keep active
   quest/plan additions and edits), diffs already reverted or superseded on
   `main`, and any PR whose merged diff already has qualifying coverage at its
   target rung (from recorded runs or equivalent prior replays).
3. Schedule every PR retained by step 2 for the exact missing reviewer seat(s)
   and/or effort upgrade its `v0.30.0` rung requires (read-only against its
   merged diff). Use the following priority order solely to order the queue,
   never to drop a retained PR or lower its required effort:
   - First: under-effort `high`-risk PRs (`XS`/`S`/`M` `high` needing Sol `xhigh`, or any missing second seat).
   - Second: zero-review (`passed with no local reviewer`) PRs.
   - Third: under-effort `XS`/`S` `medium` PRs.
   - Fourth: single-seat `M`/`L`/`XL` `medium` and `L`/`XL` `low` PRs missing their second seat or Sol `xhigh`.
4. Verify every reported `high` or `medium` finding against current `main`,
   drop false positives and already-fixed issues, and either fix small clear
   bugs directly (with tests) or file follow-up quests in `quest/` citing the
   originating PR under `## Plan`. Put `## Caused by` in the body of every
   merged PR that lands a fix (both direct fixes and fixes for follow-up
   quests), where Quest's breakage tracker reads it.
