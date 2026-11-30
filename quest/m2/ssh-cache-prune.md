# [XS] Prune old copies from the SSH cache

## Goal

`token-max --ssh` keeps `~/.cache/token-max/ssh` from growing without bound as
builds change, without ever removing a copy another audit on that destination
is running.

## Plan

Kept 2026-11-30 (maintainer, /quest-run, at the pick of
[kixel-ai/token-max#340](https://github.com/kixel-ai/token-max/pull/340)): ✅
keep this follow-up in m2 (rejected: drop it).

Provisioning through crabx stopped the copy script from deleting
every other `token-max-*` file, which raced with concurrent audits of one
destination, and left each build's copy there, including copies that do not run on that system.

- Prune by age in the copy script, such as removing copies not
  used for 30 days, and touch a copy each time the run script picks it, so a
  copy in use never ages out. Decide whether `find -mtime` is portable enough
  for the destinations `--ssh` supports (Linux and macOS) or the script should
  stay `ls`-free and compare against a stamp file.
- Test that an old copy goes, that a copy a run just used stays, and that a
  concurrent run is unaffected.
