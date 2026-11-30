# [S] Match Antigravity's skill lines to agy's own listings

## Goal

token-max's Antigravity server, skill and rule lines match `agy`'s own
`/skills`, `/plugin` and `/context` listings on a maintainer host: each skill
under the name `agy` gives it, and only the skills `agy` offers the model
described as listed for it.

## Plan

How a conditional rule loads is settled. Decided 2026-11-30 (maintainer,
/quest-run): ✅ agent runs the scratch conversation (rejected: maintainer runs
it; defer; drop the wait). In a scratch workspace with one rule per trigger,
`agy` 1.5.17's first step read the `model_decision` rule with `read_file`;
reading a file the `glob` rule matched left no step or tool call naming it;
and an `@[name](file://…)` mention of the `manual` rule showed only in the
user's prompt text. So the rule lines stay as
[kixel-ai/token-max#327](https://github.com/kixel-ai/token-max/pull/327) made
them, and `docs/semantics.md` records the result.

Comparing `doctor --details` with that session's listings: the rule lines,
no MCP servers and no installed plugins (`agy plugin list`, `agy mcp list`)
match, and the skill lines don't. In print mode, `/skills` lists nine skills;
token-max lists 18. `agy changelog` and the built-in `SKILL.md` frontmatter
explain most of the gap:

- `agy` names a skill by its frontmatter `name` and falls back to its folder
  only when the frontmatter has none; token-max names every skill by its
  folder, so it shows `antigravity_guide` and `native_swarm` where `agy` shows
  `antigravity-guide` and `swarm`. A read of a `SKILL.md` in a workspace that
  no longer exists can only be credited by its folder.
- `disable-model-invocation: true` (the built-in `swarm`) keeps a skill out of
  the model's list, so only `/name` loads it; token-max still describes it as
  one `agy` lists for the model.
- `disable-slash-command: true` hides a skill from `/skills` and `/name` only,
  so the five built-ins with it rightly stay on token-max's list.
- Four built-ins with neither flag (`generative_ui`, `mcp-app-development`,
  `permissioned-github`, `plugin`) are missing from `/skills` for a reason
  neither the changelog nor the frontmatter shows; `/context` would show
  whether the model is offered them.

`/plugin` and `/context` are interactive only, and `agy`'s interactive TUI
first asks the user to accept its Terms of Service and data-use setting.

- `agy` 1.5.17's validator ignores `skills`, `agents`, `rules` and `hooks`
  under `extensions["com.google.antigravity"]` in an Agent Plugins
  `plugin.json`, and rejects the 1.1.0 `$schema`. Read them once a release's
  `agy plugin validate` accepts them. Decided 2026-11-29 (maintainer,
  /quest-run): ✅ defer until a shipped agy reads them (rejected: implement
  now; drop)

## Waiting

- Maintainer (PC): open `agy` interactively once on a signed-in host and
  accept or decline its Terms of Service and data-use prompt, which is yours
  to answer; then an agent can compare `/context`'s skill and rule list with
  `doctor --details`. Verify by `agy` reaching its prompt without the
  onboarding screens.
- Maintainer: token-max names an Antigravity skill by its folder, while `agy`
  names it by its frontmatter `name` (falling back to the folder), so built-ins
  such as `antigravity_guide` and `native_swarm` show under names `agy` never
  uses. Which name should a skill's line use?
  - Frontmatter name (Recommended) - matches `/skills`; a read of a skill in a
    vanished workspace keeps its folder name, which differs only when the two
    do
  - Folder name - keeps one rule for found and vanished skills, but lines
    don't match what `agy` shows
- Maintainer: a skill with `disable-model-invocation: true`, such as the
  built-in `swarm`, is never offered to the model and loads only on `/name`.
  How should its line read?
  - Say it loads only when the user types `/name` (Recommended) - keeps every
    skill on its own line, with an accurate description, and counts its
    `SKILL.md` reads as uses
  - Drop its line - it costs no prompt space, but the line would no longer
    show it exists

## Related

- [Antigravity models](/quest/m1/harnesses/antigravity-models.md) - edits the
  same module
