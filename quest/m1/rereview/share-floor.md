# [M] Label spend shares taken from a spend floor

## Goal

A percentage of spend that is divided by an incomplete total says so wherever
the report prints it, not only under `--details`. It reads as a bound ("at
most N%") only when the total is a proven lower bound and the line's figure
is exact or bounded above. An extrapolated total is neither, since it can
exceed what was really spent.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ keep (rejected: drop).

Finding from the re-review of
[#271](https://github.com/kixel-ai/token-max/pull/271), verified on main:
`Spend::share` and `of_month` (`src/report.rs` ~1146-1157) divide by
`spent.usd` even when `spent.partial` is true. A line's percent then prints
bare. The caveat that the true share may be smaller appears only under
`--details` (~1929-1943) and in the note for several hosts (~1508). A
profile that priced none of its requests is enough to cause this. The fix
carries the partial flag through about 25 `share_text` and `of_month` calls.

Same area, lower confidence: `assets/demo/site.py`'s `AMOUNT` pattern requires
", N% of these hosts' spend". `share_text` drops the percent above 100%, so a
demo run with such a total exits `unparsed offer`. It fails loudly and only
for the maintainer. Make the percent optional there.
