# [XS] Retire the walk recording now that the README embeds the social clip

## Goal

`assets/demo/walk.tape` and `assets/demo/walk.gif` are gone, and every rule,
doc and quest that named `walk.tape` names `assets/demo/social.tape`, the
recording the README now embeds.

## Plan

Added by [#374](https://github.com/kixel-ai/token-max/pull/374), which moved the
README's recording to `assets/demo/social.gif` but kept the walk files, since
renaming `walk.tape` in quest plans raised that PR's review above the reviewers
available that day. Update `AGENTS.md`, `docs/releasing.md`,
`quest/m1/harnesses/opencode-replays.md` and `quest/m3/audit-docs.md`; leave
`quest/m3/audit-cost.md`'s measurements of `walk.gif` as the record they are.
