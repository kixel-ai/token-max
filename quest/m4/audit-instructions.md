# [XL] Audit agent instructions

## Goal

Audit repository agent instructions and skill stubs against recent session evidence and current harness guidance, propose edits, and update the baseline for the next run.

## Plan

- Baseline: the m3 run read evidence from 2026-12-06 through 2026-12-20 and audited the tree at `1328243e`. Start with changes since that commit and evidence since 2026-12-20.
- Evidence sources: query ClickHouse with `quest query` (`ui_writer_pulls`, `v_priced_sessions`, `v_pr_review_rounds`, `review_findings`, `v_breakages`, `decisions`) and aggregate repo-scoped Claude/Codex transcript counts on each reachable host (`fedora`, `desktop`, `mini`, `nixos`, `azure-x64`, `azure-arm`, `windows`; `kixtop` was unreachable) so transcript text stays out of output. (`quest messages` and `quest audit` were retired upstream.)
- Project instruction sizes in bytes after m3 edits: `AGENTS.md` (3,342), `CLAUDE.md` (11, importing `@AGENTS.md`), `CONTRIBUTING.md` (1,218), 13 Quest skill descriptions totaling 1,994 bytes (103–246 per entry), `skills/token-audit/SKILL.md` (1,329), and `src/skill/audit.md` (5,892). Recheck sizes after any maintainer reversions (`RISK.md` was deleted after `kixel-ai/quest` retired it in favor of PR `Size` and `REVIEW.md`).
- Loader checks: Antigravity discovered `AGENTS.md` and all 13 `.agents/skills` descriptions in full; Codex default `project_doc_max_bytes` stays 32 KiB; Claude Code reads `AGENTS.md` as fallback while `CLAUDE.md` supports older loaders and setups with native discovery disabled; OpenCode reads `AGENTS.md` and prefers `.agents` skills.
- Official guidance checked on 2026-12-20: `quest guide prompting`, Codex `AGENTS.md` (`project_doc_max_bytes`), Claude Code memory and skills (`allowed-tools` including `PowerShell(...)`), Agent Skills specification (1,024-char description cap), GPT-6.3 Astra (newly observed), Claude Opus/Sonnet 5.5, Antigravity Gemini 4 Neon, OpenCode, and T3 Code. Check live guidance and harness loads again for changed budgets and newly observed models.
- Keep the repo-specific doctor/vibes evidence and confirmation rules, transcript privacy and synthetic fixtures, and demo verification. These carry the product's data boundary or tell agents what ordinary checks do not cover. Keep contributor queue and credential rules plus the skill's home-directory fallback and restricted approvals. Upstream owns the mirrored Quest stubs.
- Before changing `skills/token-audit/SKILL.md`, verify its capability checks against the latest published CLI (`v0.2.0` at m3), save its prior released bytes under `src/skill/released/`, and list that file in `src/skill.rs`'s `OUTDATED` or `COMPATIBLE` (plus `tests/cli.rs`), or `skill install` treats the old stub as a user edit.

## Role

- advice

## Required

- [m3](/quest/m3/README.md) - runs once per milestone

## Scheduled

- 2026-12-27 - minimum date floor one week after the m3 audit
