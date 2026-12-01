# [S] Render remote errors locally for every --ssh command

## Goal

When an `--ssh` destination answers with `Outcome::Error`, this host prints
an error it formats itself. Any text from the destination is escaped and
bounded. A hostile or broken destination can no longer place arbitrary text,
such as instructions to an agent reading the output, on this host's stderr.
This applies to `doctor`, `vibes`, `sessions`, `audit` and `audit slice`.

## Plan

Decided 2026-12-01 (maintainer, on
[#355](https://github.com/kixel-ai/token-max/pull/355)): ✅ accept slice's
remote-error finding there and fix it for every SSH scope here (rejected:
render only slice's errors locally in #355).

Kept 2026-12-01 (maintainer, /quest-run, at the pick of
[#355](https://github.com/kixel-ai/token-max/pull/355)): ✅ keep this follow-up in m2
(rejected: drop it).

Today, `Session::remote_error` in `src/ssh.rs` forwards the destination's
message and location as given. An honest destination's errors are
token-max's own fixed wording plus the paths and numbers this host sent, so
the work is:

- Render each error with `crate::safe::terminal_text`, and cap its length.
- Name the host and the command, so the source is clear.
- Prefer a typed failure where the wire already has one.

Test with the fake `ssh` in `tests/ssh.rs`: a destination that returns an
error containing control characters and an overlong message is shown
escaped and cut.

## Related

- [Settle the re-review's lower-confidence edge cases](/quest/m2/rereview-edges.md) - its hostile `--ssh` destination cases
