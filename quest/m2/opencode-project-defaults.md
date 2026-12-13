# [M] Attribute OpenCode project switches under `--defaults`

## Goal

Name the effective project file for each OpenCode switch reset by
`--defaults`. Today discovery strips project switches, but the profile records
only global ones. Split from [reader plumbing](https://github.com/kixel-ai/token-max/pull/471).

## Plan

- Resolve the real layers beside the reset layers per session directory in
  `reader`. Use OpenCode's precedence in `project_servers`. A later declaration
  replaces the earlier one entirely, so a re-enabled server leaves no reset
  from the overridden file. Keep unreadable projects unresolved.
- Associate effective switches with request owners after `t3::enrich`. Test
  native and T3 profiles sharing a database across different projects.
- Carry the file and control into measured context rows where coverage and
  ownership agree. For switches without measured coverage, show one unmeasured
  line per file and switch in the report. Test both paths in CLI fixtures,
  including same-name switches in separate projects and ordinary runs.
