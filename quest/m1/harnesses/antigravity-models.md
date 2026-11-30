# [M] Name Antigravity's model and effort settings

## Goal

Each Antigravity profile gets a `Main-session effort` line naming the
settings that choose its default model and effort, and its subagent model
lines name the agent file or setting that chose each subagent's model,
instead of saying token-max reads none. Like Claude Code's and Codex's, these
lines are evidence, with no verdict, no exit code and no offered change.

## Plan

Decided 2026-11-29 (maintainer, `/quest-plan` asking which Antigravity and
Gemini settings token-max misses):

- ✅ Full parity for agy (rejected: measured lines and sources only; release
  tracking only; drop).
- ✅ No Kixel main-session pick for agy yet (rejected: Gemini 4 Neon at
  `high`, Carbon at `high`, Neon at `medium`), so no `Main-session default`
  card. The line shows what each recorded model and effort pair cost,
  without advice. A pick added later goes in `PICKS` in `src/effort.rs`.

What agy shows (`agy changelog` through 1.5.20, `agy models` and `--help`):

- A recorded model already carries its effort: the reader splits
  `gemini-4-neon-high` into `gemini-4-neon` at `high`.
- `--model` and `--effort` choose them per session. `/model` saves the
  default to `settings.json`; find the key it writes by choosing a model in a
  scratch `GEMINI_HOME`.
- The Orchestrator models (`gemini-pro-orchestrator`,
  `gemini-pro-orchestrator-neon` and `gemini-pro-orchestrator-argon`) run a
  planner and an executor. Their models and efforts are saved under
  `"orchestrator"` in `settings.json` (1.5.14), and both default to `high`
  (1.5.15). A planner and executor on the same model and effort run as a
  single agent. The line names each role's setting, and its recorded pairs
  show both roles' requests.
- Built-in subagents include `pro` (Gemini 4 Argon) and `flash` (Gemini 3.8
  Flash), plus `research` and `browser`. Custom agents are Markdown files in
  `.agents/agents/`, the config's agents folder, and `agents.json` entries,
  which [the sources quest](/quest/m1/harnesses/antigravity-sources.md)
  finds. Find the frontmatter keys that set a custom agent's model and
  effort, and whether any setting changes a built-in's model.

Agent decisions, for review:

- A subagent line reprices its recorded tokens at the cheapest current model
  agy offers in Google's catalog (Gemini 3.8 Flash today), as Claude's uses
  the newest Haiku.
- If agy has a default subagent effort setting, it gets the existing
  `Subagent default` card with Kixel's `high` pick, which is the same for
  every model that takes effort. Otherwise it gets no card.

Drop the "Antigravity has no agent setting token-max reads" comment in
`src/subagents.rs`. Update `docs/reference.md` (Main-session effort, Subagent
models, Antigravity) and `docs/semantics.md`.

## Required

- [Sources](/quest/m1/harnesses/antigravity-sources.md) - finds the custom
  agent files and manifests whose settings these lines name
