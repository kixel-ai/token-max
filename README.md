<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/kixel-ai/token-max/main/assets/logo/logo-on-dark.svg">
    <img alt="token-max" src="https://raw.githubusercontent.com/kixel-ai/token-max/main/assets/logo/logo-on-light.svg" height="64">
  </picture>
</h1>

**The default settings are costing you money.** token-max replays your Claude
Code, Codex, OpenCode and Antigravity transcripts under other settings, at API
prices, and shows which ones to change. Run this:

```sh
npx @kixel/crabx token-max doctor
```

Run it from your home directory, since npx in a checkout can run that
checkout's own packages. It changes nothing without a yes. Without Node,
[install it](#install).

## What it found

On the maintainer's last 30 days across four machines, replayed 2026-11-18:

| API cost | Sessions | Potential savings |
| --- | --- | --- |
| ~$70,508 | 12,176 | ~$5,653/mo |

That is 1,190,393 Claude Code, Codex and T3 Code requests at public API
prices. The savings are what `token-max doctor --defaults` finds for a user
with no settings files on the same history: every change it would make, 8%
of the spend. Most of it is a 1h subagent cache; the rest is a 1h main-agent
cache on usage credits, auto memory and unused or costly skills and tools.

- **Subagents: a 1h prompt cache cost ~17% less than the default 5m**, ~$3,940/mo
  of those savings. Every Claude Code user's subagents get 5m. The setting is
  `subagentPromptCacheTtl`.
- **Main agent on an API key or usage credits: 1h cost ~37% less than 5m**,
  ~$518/mo of those savings. A plan's included usage already gets 1h; API keys
  and usage credits get 5m. The setting is `promptCacheTtl`.

~ marks figures extrapolated over requests that could not be priced.
[The full results](https://github.com/kixel-ai/token-max/blob/main/docs/results.md)
have each machine, the margins and how this compares with T3 Code's own
count. Your sessions differ: run it to see yours.

![token-max doctor scanning synthetic transcripts, showing its checklist of measured changes, and writing the 1h prompt cache to settings.json](https://raw.githubusercontent.com/kixel-ai/token-max/main/assets/demo/social.gif)

<sub>The recording runs on [synthetic transcripts](https://github.com/kixel-ai/token-max/blob/main/assets/demo/home.py), not a real host.</sub>

## How it knows

1. **Reads every transcript.** Claude Code, Codex, OpenCode, Antigravity and
   T3 Code record each request's token counts. token-max reads those and
   keeps the counts, times and IDs, never a prompt or a reply. It caches what it
   reads from Claude Code and Codex in `~/.cache/token-max/scan`, so a rerun
   usually skips their transcripts that haven't changed
   ([details](https://github.com/kixel-ai/token-max/blob/main/docs/reference.md#repeat-runs)).
2. **Replays the cache.** For each request it can replay, it rebuilds what was cached, when
   it was written and whether it had expired by the next one, then plays the
   same sessions again under the other setting.
3. **Prices both.** At public API prices from a `https://models.dev/api.json`
   snapshot built into the binary, which has no HTTP client and makes no
   network request of its own unless you name other machines with `--ssh`. What
   it can't price stays unknown, never zero. Advice no transcript can price,
   such as a provider's guidance, is left to `token-max vibes`, which gives no
   verdict.

Then `token-max doctor` offers each change, shows the edit, and writes it only
after a yes, first copying the file to a
[`.token-max.bak` backup](https://github.com/kixel-ai/token-max/blob/main/docs/reference.md#backups)
unless git already keeps it. [Replay semantics](https://github.com/kixel-ai/token-max/blob/main/docs/semantics.md)
has the accounting.

## Install

```sh
curl -LsSf https://max.kixel.me/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://max.kixel.me/install.ps1 | iex
```

Each GitHub release has prebuilt binaries, built and attested by
[crabx](https://crabx.kixel.me)'s release pipeline, for Linux (x86_64 and
arm64, glibc and statically linked musl), macOS (Apple silicon and Intel) and
Windows (x86_64 and arm64). `install.sh` and `install.ps1` run crabx's
installers, which install `crabx` and then `token-max`, checking the release's
attestation, in `~/.local/bin` by default. On Windows that directory joins
your `Path` (in the running window too with `install.ps1`, in new terminals
otherwise); on macOS and Linux, add it to your `PATH` yourself if it's
missing. With Node, and from your home directory as above for either
command, `npx @kixel/crabx install token-max` does the same, and
`npx @kixel/crabx token-max doctor` runs it without installing either; with crabx 0.2.0 or later installed, that's
`crabx install token-max` and `crabx token-max doctor`. crabx needs glibc, so on Alpine use Cargo.

`cargo binstall token-max` downloads the same binary, and
`cargo install --locked token-max` builds it. On Linux and Apple silicon,
Nix builds it from source:

```sh
nix run github:kixel-ai/token-max -- doctor
```

## Run

```sh
token-max doctor                     # every Claude Code, Codex, OpenCode and Antigravity profile here
token-max doctor --since 2026-11-01  # only sessions from that date on
token-max doctor --details           # the evidence behind every line
token-max doctor --ssh devbox       # this host and devbox, each change made on its own host
token-max vibes                      # advice the transcripts can't price, with no verdict
token-max skill install              # the token-audit skill: /token-audit in Claude Code, $token-audit in Codex
token-max doctor --help
```

## What it checks

| Setting or feature | What the report says |
| --- | --- |
| Prompt cache TTL (5m or 1h) | Which lifetime would have cost less on your sessions |
| Auto-compact window | Whether a different window would have cost less, summaries included |
| Turn-end compaction | Whether Codex compacting at the end of a large turn would have cost less |
| Idle compaction | Whether compacting sessions you walked away from paid for itself |
| Tools, skills and MCP servers | What each cost to send with every request, and how often it was used |
| Instruction files | What each CLAUDE.md or AGENTS.md cost, and what shortening it would save |
| Fast mode | What the premium cost |
| Main-session effort | What each model and effort cost |
| Auto memory | What loading, reading and writing it cost, and how often it was read or written |
| Prompt suggestions, recaps, check-ins, subagent progress summaries | What each background feature cost, where it can be estimated |
| Keepalive pings | Whether pinging idle sessions would beat the cache misses |
| Subagent types | What each cost, which model and effort it ran on, and the same tokens on the cheapest current model |
| Fable weekly use | Each week's Fable spend |
| Advisor model | What the advisor's recorded calls cost, when one is set or was called |
| Messages from other sessions | What the turns messages from your other Claude Code sessions started cost, and how many arrived |

Every line of that report is measured. Advice the transcripts can't price is
in [`token-max vibes`](https://github.com/kixel-ai/token-max/blob/main/docs/reference.md#vibes),
which `doctor` offers when its walk ends: Claude Code's advice to keep a
CLAUDE.md under 200 lines, say, or a Bash timeout cap under the cache TTL.
Each is a card that names whose advice it is, never a verdict. See the
[reference](https://github.com/kixel-ai/token-max/blob/main/docs/reference.md#reading-the-report)
for how to read each line, and its sections for each check.

## More

- [Reference](https://github.com/kixel-ai/token-max/blob/main/docs/reference.md):
  every flag, report section and check, including `--ssh`, T3 Code
  and the `token-max sessions` export of each session's cost, branches and
  repositories.
- [Token audit](https://github.com/kixel-ai/token-max/blob/main/docs/reference.md#token-audit-skill):
  the `token-audit` skill, which has Claude Code or Codex read the
  `token-max audit` hotspots of a repository's sessions, from this host or over
  SSH, and offer fixes for the waste no setting changes.
- [Replay semantics](https://github.com/kixel-ai/token-max/blob/main/docs/semantics.md):
  the accounting, assumptions, sources and limits.
- [Plans](https://github.com/kixel-ai/token-max/tree/main/quest):
  the work still to come.
- To work on it, install
  [Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md) on `PATH`,
  then run `nix develop` and `just check`. See
  [CONTRIBUTING.md](https://github.com/kixel-ai/token-max/blob/main/CONTRIBUTING.md).
