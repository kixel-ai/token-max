# [S] Decide whether same-turn tool results sit after the caller's whole reply

## Goal

Place a tool result, in both `token-max audit` and `context`, where the harness actually puts it in the next prompt, settling whether the calling request's reasoning and Claude's visible reply count toward that offset.

Non-goals: attachment offsets across turns, which stay `Usage::retained_reply`.

## Plan

- Since [kixel-ai/token-max#477](https://github.com/kixel-ai/token-max/pull/477), both commands start a result after the caller's input plus `Usage::retained_reply` (`output - reasoning`, zero when reasoning is uncounted). Reviewers of that PR noted two likely misplacements:
  - Claude never records reasoning apart (`src/reader.rs` usage parse), so a Claude caller's text and `tool_use` blocks, which do stay in the next prompt, count as zero: a 600-token reply places the result 600 tokens early.
  - OpenAI keeps the current turn's reasoning items across function calls, and a tool result always returns in the caller's turn, so a Codex result likely sits after the caller's reasoning too.
- If confirmed, give tool results (same turn) a separate offset rule from attachments (cross turn), shared by both commands as `retained_reply` is now, with a synthetic test per harness and updated `docs/semantics.md` and `audit::ASSUMPTIONS`.

## Waiting

- Maintainer: Which reply tokens should a same-turn tool result sit after?
  - Whole output (Recommended) - Claude's visible reply and OpenAI's in-turn reasoning both stay in the next prompt, so the caller's full output is the closest point estimate.
  - Keep #477's rule - output less reasoning, zero for Claude; simplest and consistent with attachments, but places Claude results before the caller's reply.
