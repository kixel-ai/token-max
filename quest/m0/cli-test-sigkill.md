# [S] Find what SIGKILLs CLI test children on macOS

## Goal

`cargo test --test cli` on macOS stops failing intermittently with a spawned
`token-max` child "ended by signal: 9 (SIGKILL)" and empty stderr. Found on
[#454](https://github.com/kixel-ai/token-max/pull/454): intermittently on that
PR's head and in 1 of 7 runs on `main` at `5a1118bd`, hitting a different test each
time (`doctor`, `audit slice`, `audit`), with no DiagnosticReports crash log
and no harness timeout that kills children. Fix the root cause rather than
retrying the spawn.

## Plan

- Capture who sends the signal first (for example `log stream` for
  AMFI/codesigning or jetsam events during a looped run of the one target, or
  `dtrace -n 'proc:::signal-send /args[2] == 9/'` where SIP allows), then fix
  it in the test harness, the build, or the binary as the evidence points.

## Related

- [closing-stdout-flake](/quest/m0/closing-stdout-flake.md) - a one-off failure of the closed-stdout test that most likely is this kill
