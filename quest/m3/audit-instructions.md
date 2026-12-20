# [XL] Audit agent instructions

## Goal

Audit repository agent instructions and skill stubs against recent session evidence and current harness guidance, propose edits, and update the baseline for the next run.

## Plan

Decided 2026-12-20 (maintainer, /quest-run): ✅ move m2 link from Required to Related so m3 audits run while try-token-audit waits (rejected: keep try-token-audit gating m3 audits)

- Baseline: the m2 run read evidence from 2026-11-06 through 2026-12-06 and audited the tree at `1cffdb7c`. Start with changes since that commit and evidence since 2026-12-06.
- Hosts read and unnamed-directory drops from `quest messages`, in parentheses: desktop (35), fedora (7), mini (1), nixos (4), windows (2). Kixtop was unreachable. Collect repo-scoped evidence on each host with `quest messages --since` and aggregate on the source host so transcript text stays out of output.
- Proposed project instruction sizes in bytes: Codex reads `AGENTS.md` (3,102). Claude Code reads `CLAUDE.md` (11), which imports the same `AGENTS.md`. `CONTRIBUTING.md` is 1,218 bytes. Each harness has 11 Quest descriptions totaling 1,540 bytes (111–197 per entry). The shipped token-audit stub is 1,237 bytes and the CLI-injected prompt is 5,632. Recheck sizes after any maintainer reversions.
- The local Codex prompt contained the complete project instructions and all 11 descriptions before the edits. The tracked Claude import supports older loaders and setups with native AGENTS discovery disabled. OpenCode prefers the `.agents` copy of matching skill IDs. Antigravity discovers `AGENTS.md` and `.agents/skills`.
- Official guidance checked on 2026-12-06: all links in `quest guide prompting`, model guidance for GPT-6/6.1/6.2 and Claude Opus/Sonnet/Haiku 5.5 and Fable 5.2, and official T3 Code, Antigravity Gemini 4 Neon, OpenCode Go and DeepSeek V4.1 references. Check the live guidance and actual harness loads again for changed budgets and newly observed models.
- Keep the repo-specific doctor/vibes evidence and confirmation rules, transcript privacy and synthetic fixtures, and demo verification. These carry the product's data boundary or tell agents what ordinary checks do not cover. Keep contributor queue and credential rules plus the skill's home-directory fallback and restricted approvals. Upstream owns the mirrored Quest stubs.
- Before changing the installed skill stub, verify its capability checks against the latest published CLI and save its prior released bytes under `src/skill/released/`. List that file in `src/skill.rs`'s `OUTDATED` or `COMPATIBLE` too, or `skill install` treats the old stub as a user edit. Check review tiers for agent-instruction-only PRs against `RISK.md`.

## Role

- advice

## Related

- [m2](/quest/m2/README.md) - runs once per milestone

## Scheduled

- 2026-12-13 - minimum date floor one week after the m2 audit
