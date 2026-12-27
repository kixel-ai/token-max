# [S] Remove OpenCode from docs, demo recording, site copy and quest tracking

## Goal

Remove all OpenCode references from `README.md`, `docs/`, `assets/bench/doctor.sh`,
`site/public/index.html` static copy, `quest/README.md`, and
`quest/recurring/releases.md`, and regenerate `assets/demo/social.gif` from
`assets/demo/social.tape` so the README recording shows `doctor`'s updated
three-harness opening prompt.

## Plan

Update all remaining non-code OpenCode references after OpenCode support is
removed from the binary:

- `README.md` (`lines 9, 52, 110, 128`): drop OpenCode from the supported
  harnesses list, `--doctor` comment, and instruction-files table row.
- `docs/reference.md` (~91 matches):
  - Delete the `### OpenCode` section (`line 499`).
  - Remove `--opencode-dir`, `--harness opencode`, `OPENCODE_*` environment
    variables, OpenCode's Anthropic TTL row/subsection, OpenCode's `vibes`
    upgrade card row, OpenCode subagent/defaults/T3/audit/token-audit-skill
    prose across the file.
- `docs/semantics.md` (~28 matches):
  - Delete the `## OpenCode` section (`lines 1413-1485`) and its TOC link (`line 6`).
  - Remove OpenCode caveats/mentions (`lines 66, 70, 200, 2098, 2173-2174`; on
    `line 200`, keep the `models.dev` tiers explanation without naming OpenCode,
    e.g., Gemini and other catalog entries).
  - Rewrite `line 1501` in `## Antigravity` so it describes Antigravity's
    read-only SQLite snapshot of `conversation_summaries.db` directly instead
    of referencing the deleted OpenCode section.
- `docs/t3.md` (`lines 24-33, 48`): remove the OpenCode instance paragraph and
  idle-line reference; `opencode` is now an unsupported T3 driver like `cursor`,
  `grok`, and `pi`.
- `assets/bench/doctor.sh` (`lines 10, 66`): stop copying `~/.local/share/opencode`
  into the benchmark staging home and update the header comment.
- `assets/demo/social.gif`: `doctor`'s opening line dropped OpenCode, so build
  release and rerun `assets/demo/social.tape` per `AGENTS.md`:
  `cargo build --release --locked && nix shell nixpkgs#vhs nixpkgs#python3 -c vhs assets/demo/social.tape`
  (removing `.tmp/social.mp4` and `.tmp/demo` if left untracked).
- `site/public/index.html`: update the static copy (`lines 7, 16, 40, 42, 125`
  — meta description, `og:description`, hero eyebrow, hero lede, and Read card)
  to name Claude Code, Codex and Antigravity. Leave the recorded `<!-- doctor -->`
  / `<!-- results -->` transcript (`lines 158, 229, 250`) for the maintainer-host
  regeneration quest.
- `quest/README.md` (`line 5`): drop OpenCode from the Goal sentence.
- `quest/recurring/releases.md`:
  - Remove OpenCode from Goal (`line 5`), each-run instructions (`lines 28-30`),
    baseline (`lines 57-59`), the 2026-11-29 coverage note (`lines 72-75` — note
    OpenCode tracking ended when OpenCode support was removed, keeping Antigravity
    CLI `agy` tracking), and OpenCode notes/rejected bullets (`lines 85-88,
    129-131, 138-139`). Do not touch `quest/parked/`.
- `quest/m4/claude-mcp-server-skills.md`: if still present when this quest runs
  (likely already deleted by [#553](https://github.com/kixel-ai/token-max/pull/553)),
  drop its two OpenCode notes (`lines 45, 50`).
- Do **not** edit `AGENTS.md` here; it has its own `[XS]` quest so this PR lands
  without waiting on rule-edit confirmation.

Verification:

- Run `just check`.
- Confirm `rg -i opencode README.md docs/ assets/ quest/README.md quest/recurring/releases.md`
  returns no matches (or only a brief historical note in `quest/recurring/releases.md`
  if kept).

## Required

- [Remove OpenCode harness support from the CLI, library and tests](/quest/m4/remove-opencode/code.md) - docs, `social.gif`, and site copy must reflect the removed OpenCode support and `doctor`'s updated opening prompt

## Role

- code
