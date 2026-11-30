# [L] Shorten repeat doctor runs beyond the scan cache

## Goal

An unchanged or slightly updated large history's doctor report arrives much
sooner than the scan cache alone makes it, with the same report, details and
exit status.

## Plan

With the scan cache, an unchanged 30 GB history (33,011 Claude Code and Codex
transcripts, 1.39M requests) ran about 55% fewer user-mode instructions than
main, but its wall time fell far less. It still reads about 7.5 GB per run
outside the transcripts, mostly T3 Code's 20 GB `statev2.sqlite`. Analysis
takes about 140 s of the run and is never cached. Decoding and applying cache
entries runs on the scan's single thread, and peak RSS rose from 6.2 to
7.4 GiB.

Profile an unchanged run end to end before choosing what to change: entry
decoding and applying, T3 attribution, OpenCode and Antigravity reads, and
analysis. Candidates include the following:

- Decode entries on worker threads ahead of applying them.
- Apply a cache hit's effects as they decode, rather than collecting them
  first, which raises peak RSS.
- Emit a Session effect only when it differs from the file's last, and
  SubagentKind once per file. Both are now emitted per record in every scan.
- Key T3's attribution on the database's state.
- Reuse analysis results whose inputs did not change. Measure on a quiet
host. Desktop's gateways and agents moved wall times by up to 2× between
identical runs, so report instruction counts beside wall time.

## Related

- [Faster doctor scans](/quest/m1/doctor-speed/README.md) - the epic this continues
