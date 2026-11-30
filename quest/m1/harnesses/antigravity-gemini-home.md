# [S] Find which directory agy reads when GEMINI_HOME is set

## Goal

token-max finds the Antigravity CLI's profile where `agy` itself keeps it when
`GEMINI_HOME` is set, and the docs say which `agy` versions honor the
variable.

## Plan

- token-max reads `$GEMINI_HOME/antigravity-cli` when `GEMINI_HOME` is set
  (`antigravity::gemini_home`). On 2026-11-30, `agy` 1.5.17 run with
  `GEMINI_HOME` set to an empty scratch directory still wrote its log and
  state to `~/.gemini/antigravity-cli` (its log reads `Failed to resolve
  GeminiDir ".gemini" ... falling back to default`), and the string
  `GEMINI_HOME` appears nowhere in its binary. T3 Code's ACP instances do get
  their own directory, so check how T3 points `agy acp` at it (perhaps a
  `--gemini_dir` flag) before changing anything.
- Check `agy changelog` for a version that adds or drops the variable; if
  `agy` ignores it, read `~/.gemini` for the CLI and keep `GEMINI_HOME` only
  where T3's instances need it.
- Never run `agy` against the real `~/.gemini`: even a read-only `-p "/model"`
  writes its log and state there. Use a scratch `HOME`.
- Maintainer decision (2026-11-30, [PR #343](https://github.com/kixel-ai/token-max/pull/343)): ✅ keep this follow-up (rejected:
  drop it).
