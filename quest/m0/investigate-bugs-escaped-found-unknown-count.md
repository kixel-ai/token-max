# [M] Investigate bugs/escaped/found:unknown (count) and ship/pickup (h)

## Goal

Kixel Quest measured what the Plan lists and filed it here on its own. For each finding:

1. Diagnose its cause, starting from the culprit's diff and sessions where it has them.
2. Have a second session, one that did not write the diagnosis, try to refute it, and diagnose again when it does.
3. Fix it, accept it with the reason recorded in this Plan, or improve on it further. A fix carries the measurement that shows it.

Then look past the finding: make the related improvements the diagnosis turns up where they fit here, and add the rest as follow-up quests.

## Plan

Each finding keeps the comment Kixel Quest finds it by, so a later run that sees it again adds its sighting here instead of filing it anew.

### `bugs/escaped/found:unknown (count)`: bottleneck

<!-- kixel.quest finding {"series":"bugs/escaped/found:unknown (count)","culprit":null} -->

- Series: [`bugs/escaped/found:unknown (count)`](https://kixel.quest/factory#bottlenecks-1447578188).
- 2026-11-30: 1 against a baseline of 0, +1. Worsening: its last 7 days ran worse than the 30 before, median 1 over 7 days against 0 over 30, one-sided Mann-Whitney U, p = 0.0005299, under 0.01 over the 4 series tested; 44.44% of its measure.

### `ship/pickup (h)`: bottleneck

<!-- kixel.quest finding {"series":"ship/pickup (h)","culprit":null} -->

- Series: [`ship/pickup (h)`](https://kixel.quest/factory#bottlenecks-1447578188), in h.
- 2026-11-30: 0.4785 h against a baseline of 0.4785 h, +0 h (+0%). The largest share of time to ship, 35.29% of its phases over the 30 days to 2026-11-30; too few measurements for a trend.
