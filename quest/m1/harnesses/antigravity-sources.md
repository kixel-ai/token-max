# [M] Read every rule, skill, plugin and agent source Antigravity loads

## Goal

Antigravity's MCP server, skill and rule-file lines cover everything the
Antigravity CLI (`agy`) loads as of 1.5.20, not the subset token-max finds
today, and each line names the file or manifest that adds it. An MCP server
whose tools load eagerly says so on its line. The cost of each stays
unmeasured, since no transcript records the prompt that carried it.

## Plan

Decided 2026-11-29 (maintainer, `/quest-plan` asking which Antigravity and
Gemini settings token-max misses): ✅ full parity for agy: every setting
`doctor` can price, the sources token-max misses, `vibes` cards for Google's
guidance, and agy in the release check (rejected: measured lines and sources
only, with no cards; release tracking only; drop).

`antigravity::features` reads `GEMINI.md` and `AGENTS.md` in `GEMINI_HOME`,
`config/mcp_config.json`, `config/skills`, `antigravity-cli/skills`, the
built-in skills and plugins, `config/plugins`, and each workspace's
`.agents/skills`. `agy changelog` through 1.5.20 names these sources it
leaves out:

- `~/.agents/skills`, the user-global cross-tool skills (1.5.16). A skill in
  `~/.gemini` wins a name collision.
- `~/.gemini/config/GEMINI.md`, `~/.gemini/config/AGENTS.md` and the
  `~/.gemini/config/rules/` folder. agy adds a rule once when two of these
  paths are symlinks to the same file, as this host's `~/.gemini/AGENTS.md`
  is, so count it once.
- A workspace's `.agents/rules/`. Read each rule's frontmatter trigger and
  credit a rule with every window conversation in its workspace only where it
  loads every turn. Otherwise credit the reads the transcripts record, or say
  its uses are unrecorded. Check on agy which triggers exist and how a
  conditional rule's load shows in a transcript.
- The `skills.json`, `rules.json`, `agents.json` and `plugins.json` manifests
  in `~/.gemini/config` and in every `.agents/` directory from the workspace
  up to its project root. A directory entry loads only the items directly
  inside it unless `include_only` names nested ones. Skip a workspace entry
  that leaves the workspace or its repository root through an absolute path,
  `../` or a symlink, as agy does.
- Workspace plugins listed in `.agents/plugins.json`, each counted by the
  servers, skills and rules it bundles, as configured plugins are.
- Each plugin's components, in the format its `plugin.json` declares. A
  plugin with an Agent Plugins `$schema` keeps its MCP servers in
  `mcp.json`, not `mcp_config.json`, which token-max alone reads today. agy
  1.5.x fixed its own listing of such plugins, which had read the wrong
  file. A plugin can also declare skills, agents, rules and hooks in its
  manifest, under `extensions["com.google.antigravity"]`, or in a
  plugin-root `skills.json`, `rules.json` or `agents.json` where its format
  supports one. Build one
  inventory of plugin components, servers and agents included, for
  configured, built-in and workspace plugins alike.
- Per-server `tools.eager` and `enabledTools` in each `mcp_config.json`. An
  eager tool is sent in every prompt rather than loaded on use. The server's
  line says which of its tools load eagerly, still with its cost unmeasured.

Read only names, paths, manifest entries and rule frontmatter, never a rule's
or skill's body. `agents.json` and `.agents/agents/` feed
[the model settings quest](/quest/m1/harnesses/antigravity-models.md), so
expose the custom agents found here for it to reuse.

Test with synthetic `GEMINI_HOME` and workspace fixtures. Check the result
against `agy`'s own `/skills` and `/plugin` listings on a maintainer host.
Update `docs/reference.md#antigravity` and `docs/semantics.md#antigravity`.

## Related

- [Share the readers' plumbing](/quest/m2/harness-plumbing.md) - edits the
  same module
