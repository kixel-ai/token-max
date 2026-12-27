# Reference

Every flag, report section and check. [Replay semantics](semantics.md) covers
the accounting underneath.

- [Running it](#running-it) · [Applying changes](#applying-changes) · [Profiles](#profiles) · [Other hosts over SSH](#other-hosts-over-ssh)
- [Prices](#prices) · [Plans and API prices](#plans-and-api-prices) · [Window](#window) · [Exit codes](#exit-codes-and-unreadable-lines)
- [Reading the report](#reading-the-report) · [Without questions](#without-questions) · [Evidence for each check](#what-each-line-does) · [Vibes](#vibes)
- [Session export](#session-export) · [Transcript audit](#transcript-audit) · [Token audit skill](#token-audit-skill)

## Running it

`token-max doctor` prints the report. When stdin and stdout are both a
terminal, it instead offers its changes, as a [checklist](#the-checklist) or
line by line in a walk that prints the report after its questions.
[`token-max vibes`](#vibes) prints the advice the transcripts can't price,
which `doctor` leaves out.
[`token-max sessions`](#session-export) and [`token-max audit`](#transcript-audit)
print JSON for other tools, and `token-max skill` installs and serves the
[`token-audit` skill](#token-audit-skill). Bare
`token-max` prints the commands and
exits 2. Options follow a command. `--version` and `-v` print the package
version on their own or after any command. Relative paths resolve from the working
directory. Reports go to stdout; diagnostics go to stderr; exit codes are as
described below. Ctrl-C cancels the running analysis: SIGINT or SIGTERM exits 2
with no success report.

`npx @kixel/crabx token-max doctor` runs `token-max doctor` from the newest
release at least a day old without installing it, and `crabx token-max doctor` does the same
where [crabx](https://crabx.kixel.me) 0.2.0 or later is installed: crabx downloads the
release archive for this platform, checks its attestation, caches it, and
runs it with the terminal, so the changes are still offered. Unpinned, crabx
skips releases less than a day old (its `--minimum-release-age`, default
`24h`); `token-max@0.1.1` pins one. Run npx from the home directory or another
directory you trust, since in a checkout it can run that checkout's own
packages and registry; in PowerShell where scripts are disabled, type
`npx.cmd`. Options follow
`doctor`, as in `npx @kixel/crabx token-max doctor --since 2026-11-01`.
`npx @kixel/crabx install token-max` (or `crabx install token-max`) installs
`crabx` and a `token-max` launcher in `~/.local/bin` (or `CRABX_INSTALL_DIR`),
and `install.sh` and `install.ps1` from max.kixel.me run crabx's installers to
do the same without Node. On Windows crabx adds that directory to the user's
`Path`, which terminals opened afterwards pick up (`install.ps1` also adds it to
the running one); on macOS and Linux it only says when `PATH` lacks it, so add it there
before running `token-max` by name. crabx won't replace a `token-max` there
that it didn't install, such as 0.0.1's installer put there; delete that one
first. crabx installs only on glibc Linux, so on musl, such as Alpine, use
`cargo install`. `cargo binstall token-max` downloads the same release binary,
`cargo install --locked token-max` builds it, and
`nix run github:kixel-ai/token-max -- doctor` builds it from source on Linux
and Apple silicon. 0.1.0's `run.sh` and `run.ps1` are retired: they now only
print these commands and fail.

token-max never checks for a newer release, so upgrade it the way it was
installed: an unpinned `crabx token-max`, and the launcher
`crabx install token-max` puts in `~/.local/bin`, pick up each release a day
after it is published,
and Cargo and Nix upgrade it with their own commands. Supported harnesses change fast enough that an
older build's advice, and the [prices](#prices) it bundles, can be out of date;
the report dates its prices.

### Repeat runs

`doctor` and `vibes` keep what reading each Claude Code and Codex transcript
derived in `token-max/scan` under `$XDG_CACHE_HOME` or `~/.cache`, apart from
the downloaded binaries. An entry holds what the report
is built from: counts, times, IDs and digests, and metadata such as working
directories, branch names, repository URLs, file, skill and tool names, the
first sentence of each tool and skill description, native session IDs, and,
with T3 Code, the native turn, message and record IDs it joins on. It never
holds a prompt or a reply. Entries are compressed and, on Linux and macOS, readable only by you; on
Windows they take the directory's permissions. On a
large history they took about 6% of the transcripts' size.

A later run applies an unchanged transcript's entry instead of reading the
transcript. It reads a transcript again when the file's identity, length,
modification time or change time changed, or the subagent metadata beside it,
and when its
profiles, their roots, `--since`, whether T3 Code is configured, or the
token-max build differ. It compares the file as the run found it, without
opening it again, and keeps a new entry only when the file it read still
matched. Each transcript keeps one entry, so a run with another
`--since` replaces it. A relative `--since`, such as `7d`, moves its bound on
every run, so it neither uses nor keeps entries. Windows reports no change
time, so there a same-length rewrite that restores the modification time goes
unnoticed. A transcript that depended on an earlier one, such as a request that names a shape another
transcript recorded or a reply whose earlier copy prices the compactions after it, is read again when what it found there changed. One
written in the 2 seconds before the scan began is read but not kept, since a
later write in the same clock tick could leave it looking unchanged. An entry
is replaced whole, so an interrupted or concurrent run leaves the old entry or
the new one, and a damaged entry is read as none. A deleted transcript's entry
is removed at the end of the next run.

Settings, prices, T3 Code's database, OpenCode and Antigravity are read on every
run, and the analysis always runs again, so the cache changes only how long a
run takes, never its report. Deleting the directory is always safe: the next
run reads every transcript. `sessions`, `audit` and the scans on `--ssh`
destinations keep none, though they keep the [window summaries](#session-export) that choose which
transcripts a `--since` window or a `--session` selection reads.

## Applying changes

On a terminal at least 48 columns by 20 rows, `doctor` shows its changes as an
inline [checklist](#the-checklist) below the prompt. With `--plain` or
`--details`, or on a smaller terminal, it walks through them line by line, as
the rest of this section says. `--no-interactive`, `TERM=dumb` and a set `CI`
print the report instead, as [Without questions](#without-questions) says.

After the scan, the line-by-line walk opens with one header line naming what it read: the
requests, the sessions they ran in (each subagent counted with the session
that spawned it), the window and their cost. The
[savings against the defaults](#savings-against-the-defaults) line follows it,
so a run with nothing to change still shows what the settings already save;
with `--ssh`, one total across hosts and its one such line come first instead.
It then walks through each change it can
make, after a headline counting its questions and the changes they cover,
across every settings file, recommended and worth considering alike, biggest
monthly saving first. Each change is a card. Its first line is a counter, such
as `[1/4]`, and the setting's name, with its saving per 30 days in dollars and
as a percent of this host's spend over the window (the base the report's
percents use; with `--ssh`, every host's spend together, as
[On SSH hosts](#on-ssh-hosts) says) at the right. Next comes the current value and the offered one,
such as `5m -> 1h`, with whether it is recommended or worth considering.
Then `What` gives one plain sentence on what the setting or
feature does (see [What each line does](#what-each-line-does)), and `Why`
gives what was measured, such as the requests a replay covered or a tool's
uses and what each cost, and why the change makes sense. A card leaves out the
edit, which repeats the value change; the confirm shows every accepted edit
once, as a diff. A change whose saving was not measured, such as turning off
a Codex catalog skill, comes after the measured ones and says so.

When the walk ends, and [`vibes`](#vibes) has advice for these profiles,
`doctor` asks whether to show it. A yes walks through `vibes`' cards from the
same scan, with nothing read or asked again, and with its own confirm before
anything more is written. Without a terminal, the report ends with one line
naming `token-max vibes`.

Each change joins a section, which the walk asks as one question and the
report lists as one row. A tool, skill or MCP server's change joins the
section of its kind and reason, across every profile, such as never-used
skills or MCP servers over $1 per use, whatever it saves. The reasons are
never used, no use recorded where the window cannot rule one out, over
`--max-cost-per-use` per use, and a redundant copy of a Codex catalog skill
whose most-used copy stays. Each reason is its own section, so a yes to
never-used features never also removes one in use, and so is each offered
value: skills set to typed only and skills turned off are two sections. The
main-agent and subagent prompt cache TTLs are one section, whose value names
each change, such as `main 5m -> 1h, subagent 1h -> 5m`, with its profile when
the changes span several, and its host, such as `main (devbox) unset -> 1h`,
when they span hosts under `--ssh`. Any other setting,
such as auto memory, is a section of its own across profiles.

A section is one question ranked by its combined saving. Its card names how
many changes it holds and the largest few, such as `dataviz, code-review, run
and 16 more`, and takes `y` for all, `n` for none, `q` to quit or `s` to split
it and answer each member, as `git add -p` splits a hunk; a section of one is
asked as that change. A member's card names its settings file or profile when
several profiles were read. Features whose savings were not measured, such as
Codex catalog skills, form sections of their own after the measured questions.
A section saving under $1/mo in total, including a lone small change such as
a check, is not asked: one dim line says how many changes were left out, and
the list after the walk shows them among those not accepted. `vibes`' card
that says the walk skips a change too small to ask, such as auto memory's,
judges its section's total, not the one change's, leaving out a member whose
file refuses its edit, which the walk lists as a step by hand. Under `--ssh`
that total sums every host's members, as the walk's section does, so another
host's changes can leave the card to the walk.

Each question takes `y`, `n` or `q`, and a section also `s`; anything else asks
again. An answer only selects: after each yes, a running total sums the
accepted changes' own savings, in dollars and as a percent of this host's
spend, and says that overlapping changes may save less, since each saving holds
every other setting constant. An accepted change whose saving was not measured
is counted beside the total, not in it, and so is one that saves only when an
unset default would otherwise be the other value, such as an unset main-agent
cache TTL, as an "up to" figure. A saving that leaves part of its cost
unmeasured, such as Codex memory generation, counts what was measured, and the
total says so. A `q`, or end of input, ends the walk and leaves the rest
unaccepted.

The report follows, its list grouped: the accepted changes first with the
total, then the ones not accepted, then the steps to take by hand, such as a
change something else would override, whose steps and reasons the closing
`STEPS BY HAND` section gives, then every other line,
each group ranked as the report ranks it. A section split in the walk shows
its accepted members as one row and the rest as another, and each step by
hand keeps its own line. Then the confirm shows how each settings file would change, as
a diff with a line of context around each change, removed lines in red and
added ones in green. Values that may be secrets show as `••••` (`****`
without Unicode), keeping their keys: each variable, header or launch argument
of an MCP server (`env`, `headers` and `args` in Claude Code, `env`,
`http_headers`, `bearer_token` and `args` in Codex, a profile's servers
included; see [OpenCode](#opencode) for OpenCode's masking), each variable in a Claude settings
file's `env` block that no accepted change sets, Claude Code's credential
helpers (`apiKeyHelper`, `awsAuthRefresh`, `awsCredentialExport`,
`gcpAuthRefresh`, `otelHeadersHelper`) and signed-in `oauthAccount`, each Codex
model provider's `http_headers`, `query_params` and
`experimental_bearer_token`, and each variable in Codex's
`shell_environment_policy.set`. In any URL in a value, such as a remote MCP
server's, the userinfo, each query parameter's value and the fragment show
masked too, and a URL whose userinfo can't be told from its query shows masked
whole; comments show as written. A Codex `config.toml` that does not parse
shows every line masked. Then one question asks whether to write the accepted
changes, naming each file; nothing is written before that yes, end of input is a no,
and a no says nothing was written. Each file is then written once, with every
edit accepted for it. After the confirm, a `NOT WRITTEN` section per file
lists every edit left unwritten, whether declined at its question or at the
confirm, one line per key as the report's closing sections show them, including
the MCP server removals and `deniedMcpServers` entries offered after a yes and
the cleanup of servers off already, then the steps by hand, so each can still be made by hand, which also suits a file
another tool rewrites, such as a dotfiles manager. Either answer exits 0. A
write that fails still prints the files written before it and these sections,
then the error: an edit reads as not written only when it is known to be
unapplied. A destination whose write fails names the files it wrote first, as
this host does. When a destination's reply to its write is lost or its write is
cut short, none of its accepted edits is listed, and the error says it may have
written its settings files and to run `doctor` again.

Only a profile's own `settings.json`, Codex `config.toml` or global OpenCode
config (`opencode.json`, `opencode.jsonc` or `config.json`) is edited,
including Claude's `env` block (plus `~/.claude.json`, or `.claude.json` under
`CLAUDE_CONFIG_DIR`, when removing a user- or local-scope Claude MCP server). An edit sets the setting that decides the
current value, as its line's `Set in` names it, so a change is applied only
when that owner is the profile's file, or the default no file sets. A line
that covers several profiles, such as native Claude Code and a T3 instance
sharing `~/.claude`, is one edit to the file they share. A tool, skill or MCP
line whose requests were copied into the histories of profiles with different
files, so any of them could have made them, is a step by hand naming each
file. A shell
variable, a project, local or managed settings file, or T3 that owns it makes
the change a step by hand naming that owner, and so does a Codex skill whose
`SKILL.md` path the catalog does not resolve. A tool, skill or MCP switch is
left by hand when a file that outranks the profile's for some recorded session,
such as a project's settings, a managed file or a named Codex profile, sets the
same switch; a Claude `permissions.deny` rule adds to every file's rules, so it
is always applied. Auto memory is left by hand when a named profile or a project
whose trust is unrecorded may set it, naming those files. Two lines that want
one setting at different values, in one file or two names a symlink makes one
file, leave it by hand too.

The edit keeps the file's other settings and their order. `settings.json` is
rewritten as indented JSON with the file's indentation, the form Claude Code
writes it in; `config.toml` keeps its comments and formatting. A list gains the
value once, and a Codex `[[skills.config]]` entry with the same `path` is
updated in place. Each file is read when the walk starts and again before
writing; if it changed in between, nothing is written and the run fails. A
file is replaced atomically with its owner, group and permission bits kept, and
its replacement is never readable by more people than the file was; a new file
is readable only by you. Other access controls, such as an ACL, are not copied.
The file is checked once more just before it is replaced. A symlink is written through to its target, which the summary names, and
profiles whose files resolve to one file share one write. A read-only target, or one
that cannot take the edit, such as a `permissions` that is not an object, makes
the change a step by hand naming the resolved path. Ctrl-C at any question,
the last included, exits 2 with no settings changed.

### The checklist

The checklist draws in the terminal's own scrollback, not a separate screen,
and redraws in place as keys move through it. It follows the same question about
how each Claude profile pays; after a skip, `b` cycles an unset main-agent cache
TTL's saving between "up to" both defaults, the API's 5m and a plan's 1h, and
rechecks it. A box at the top sums the checked changes' savings as the walk's
running total does, the "up to" ones apart, beside the scan's counts and the
[savings against the defaults](#savings-against-the-defaults).

Each row is a [section](#applying-changes), marked `✗` for a recommended change
and `!` for one worth considering, with its saving and a bar scaled to the
largest. A recommended section saving at least $1/mo starts checked; one worth
considering, such as a tool over `--max-cost-per-use`, starts unchecked, and
each such feature over its budget is a row of its own. Sections saving under
$1/mo fold into one line that `m` opens (on the `vibes` tab, `m` also reveals
quiet cards). On the `Measured` tab, `a` selects all safe recommended sections
saving at least $1/mo (clearing other checked rows) or clears all selections
when they are already checked, and `?` toggles the scan's caveats (scrolling
them with PgUp and PgDn). `→`
(`l` or `i`) opens a row's proof and `←` (`h` or `Esc`) closes it: the words
from the report line on what the setting does and what was measured, then what was replayed, such as both cache TTLs' cost over the
window, cost per use against the budget, or every member's saving. A proof
taller than the window scrolls with PgUp and PgDn. `s` splits a section into
its members, each checked on its own. A section that turns off Claude Code or Codex MCP
servers shows a second box, unchecked, for removing their configuration entries and
blocking them by name, as the walk's follow-up question offers; `r` checks it.
Every setting the report keeps follows under `ALREADY GOOD`, each with what it
saves against its default when measured; kept features saving under $1/mo fold
into one count. Steps by hand print when `Enter` closes the checklist or after
a write; `q` and `Esc` leave without them.

Each row is a section across every host, as the walk asks it. `Tab` or `v`
switches to `vibes`' cards from the same scan, each unchecked, each opening to
its own advice and sources;
an SSH destination's show without a box, since asking it for them would swap
its offers, so `token-max vibes` applies them. A card that another card's
change rebuilds, such as the advisor card once an Opus main default is
checked, shows its rebuilt version, as the walk would ask it after a yes. So
does a card whose clash with another card's change a rebuilt card ends or
starts: it is offered as weighed beside the rebuilt cards while the change
they wait on is checked, and as read when it is unchecked or declined.

`Enter` shows the checked edits as the diff the confirm above describes, its
long lines wrapped, scrolled with `↑`/`↓` (`k`/`j`). `y` writes all checked
edits (including lines scrolled off screen), refused only if the terminal
shrinks below the checklist's minimum size so the review screen cannot fit;
`Esc`, `←` or `n` goes back and `q` leaves with
nothing written. A held or repeated Enter never writes, since `y` is its own
key. After a write the checklist prints what each host wrote; when a write
fails, the files written before it print before the error. `q`,
`Esc` (after closing any open proof or caveats) or Ctrl-C at the list writes nothing. Once the checklist closes, `doctor`
asks whether to show `vibes`' advice, as the walk does, and a `y` opens it as a
checklist of its own. A card written from the `vibes` tab is neither counted
nor shown again there, and a card rebuilt on it reads as rebuilt.

### Backups

Before replacing a settings file, `doctor` copies it as it was to
`<file>.token-max.bak` beside it (beside the target of a symlink), so the last
accepted change is undone by copying the backup back. There is one backup per
file, overwritten on each write; an older change is not kept. The copy has the
file's owner, and on Unix only the owner's read and write permissions (`0600`
at most), since these files can hold secrets such as an MCP server's `env`. The
confirm names each backup before the question, and the closing line names each
one written.

Every existing file is backed up, even one git tracks with no uncommitted
changes, so a `.bak` beside a project's `.claude/settings.json` shows up as a
file git does not track. `doctor` never runs `git` to tell: a repository's
config can make `git status` run a command, such as `core.fsmonitor` or a
clean filter, and a cloned project is anyone's to configure. A file that does
not exist yet has nothing to back up.

Every backup is staged as a temporary sibling before any settings file is
written, and each replaces the earlier `.bak` once its own file is written, so a
failed write leaves the earlier `.bak` able to undo the previous run. A failure
to stage a backup writes nothing, leaves every earlier backup as it was, and
fails the run with the reason. When a staged copy cannot replace `.bak` after
its file is written, such as when a directory sits at that path, the write
stands and the staged file stays on disk and is named as that write's backup.
For `~/.claude.json`, the backup
holds the text re-read under Claude Code's lock, the text the removal was made
to, not what the walk read at the start.

### Removing MCP servers

Turning a never-used Claude Code or Codex MCP server off leaves it
configured. After a yes to
one, or to a group of them, the walk offers to remove each one's configuration
too, in one question for the group and one for each server answered alone. It
names the entry and file: a Claude Code user-scope `mcpServers.<name>` or a
local-scope `projects.<path>.mcpServers.<name>` in `~/.claude.json` (or
`.claude.json` inside the directory a `CLAUDE_CONFIG_DIR` names, even
`~/.claude`), or a Codex `[mcp_servers.<id>]` table, with its subtables, in
`config.toml`. Comments directly above a removed table go with it. A Codex
server that a project's or named profile's configuration also declares is a
step by hand, since that layer may rely on the rest of the user's table, and
so is one the system `/etc/codex/config.toml` declares, which would start
again once the user's table turning it off is gone. So is a table the user's
`config.toml` no longer declares when the walk runs.

Some Claude Code servers are not in a file token-max edits: one in a project's
`.mcp.json`, which everyone using the project shares, a plugin's server
(`plugin_*`), a claude.ai connector (`claude_ai_*`), or one found in none of
those files, such as from `--mcp-config` or `managed-mcp.json`. The same
question offers to block each of these instead, adding
`{"serverName": "<name>"}` to
[`deniedMcpServers`](https://code.claude.com/docs/en/settings-reference#deniedmcpservers)
in the `settings.json` the turn-off edits, once. Claude Code then connects no
server by that name, wherever it is configured, and the plugin's skills and the
connector on claude.ai stay. The name is the one Claude Code matches:

- a project's server, by its key in `.mcp.json`;
- a plugin's server, as `plugin:<plugin>:<server>`, read from its tools'
  `plugin_<plugin>_<server>` prefix only when that has no other `_`, since
  Claude Code writes any character but a letter, digit or `-` as `_`;
- a connector, by the display name, such as `claude.ai Slack`, that the state
  file's `claudeAiMcpEverConnected` records and that gives its tools their
  prefix, once collapsed as Claude Code does (`claude.ai Slack (2)` gives
  `claude_ai_Slack_2`);
- a server found in no file, by its tools' prefix, only when that has no `_`.

The newest Claude Code each profile on the line recorded must match the entry
by name: 2.1.182 for a plugin's server, 2.1.330 for a connector, whose name
entry before then also hid other connectors at its URL, 2.1.83 for one found in
no file, and 2.1.0 for a project's. These were measured by loading each kind
of server under an entry, except the connector's, which is from Claude Code's
changelog. Where a name can't be spelled, two recorded names give one prefix,
a declared key and a plugin or connector give one prefix, a recorded tool's
name holds another `__` after the server's, the Claude Code is older, or
`deniedMcpServers` is not a list, the walk names
the step to take by hand instead: remove it from `.mcp.json`, uninstall the
plugin (naming how to start each Claude Code whose requests carried the
server, while every profile on the line still counts for name collisions and
versions), disconnect the connector at claude.ai, or remove it where it is
configured. Where only the Claude Code is older, the step also offers
[upgrading it](#harness-upgrades). `disableClaudeAiConnectors` is never offered, since it turns off
every connector, including ones added later.

A server whose name holds `__` or ends in `_`, known from its MCP
instructions, has its tools counted under the shorter name before that `__`,
so its own line shows no use; its removal and its block are steps by hand.

The last question offers to remove servers that are off already, as cleanup
that saves nothing: a Claude Code server whose tools the user's
`settings.json` denies with `mcp__<name>` or `mcp__<name>__*`, or a
local-scope server turned off in its project with `/mcp`
(`disabledMcpServers`), and a Codex server with `enabled = false`. A server
with only some tools denied is not offered, nor a Codex server another layer
also declares, since that layer may turn it back on. The confirm's diff shows every
line it removes, with secret values masked. Claude Code rewrites `~/.claude.json` while it runs, so that file is
not refused when it changed during the walk, unless an entry it would remove
now holds something other than what the diff showed. It is written before any other
file, under Claude Code's own lock (`~/.claude.json.lock`), taken before any
backup is staged and held until its backup is committed and it is replaced, and the removal is made to its
current text. A lock held for over 5 seconds stops the run before anything is
written. A stale lock, one not refreshed for 10 seconds, is not taken over:
the error asks to remove it if no Claude Code is running, since Claude Code
takes it over itself. Claude Code re-reads the file under that lock before each save,
so the removal survives sessions already running, which keep the server until
they restart.

Without a terminal, `doctor` changes nothing: the report ends with the edits
its changes name, as [Reading the report](#reading-the-report) describes. A
section's row names the settings its members change, such as
`skillOverrides.*`, and `--details` lists each member under it.

### On SSH hosts

With `--ssh`, the walk offers every host's changes in one list, biggest saving
first across hosts. A section gathers its kind and reason's changes from every
host, so never-used skills on two hosts are one question whose saving sums
both, and its card names its hosts under `Hosts` (`Host` when it holds one
host's changes). Splitting a section asks each member on its own, biggest
saving first, naming its host, and a member whose name another host shares
reads as `dataviz on devbox`. The last question offers to remove the servers
that are off already on every host. The running total sums the accepted
changes of every host, as a percent of the hosts' spend together. After the
line-by-line walk, one report follows, marked with each host's answers (the
checklist prints none), and the confirm shows every
host's diffs and names each file as `host:path`, such as
`devbox:~/.claude/settings.json`.

Each destination's own token-max reads, checks and writes its files, so the
rules above hold there as they do here: which edits apply, the masked diff,
the check that a file did not change during the walk, Claude Code's lock and
the `.token-max.bak` backups. The destination sends the changes it can make and
keeps its files; this host sends back only which ones were accepted, and the
destination makes those and nothing else. After the yes, this host's files are
written first, then each destination's in the order given. A host that fails
stops the run before any later host is written: the summary names what each
host already wrote, and the error names the host that failed and the hosts left
unwritten. A destination's write is done once it reports its files: one that
fails after that fails the run when every host has been walked, and stops no
later host's write. If the connection drops while a destination writes, its files may or
may not have changed, and the error says to run `doctor` again.

Ctrl-C before the confirm stops every destination with nothing written. After
the yes, Ctrl-C starts no further host's write. A write already under way on
this host finishes. A destination's write may still finish there after this
host stops waiting for it, so the error says it may have written its settings
files and to run `doctor` again. The run exits 2 when the Ctrl-C left a host unwritten or stopped
waiting for one, naming each. A Ctrl-C that lands as the last write finishes
cuts nothing short, so the run reports what it wrote and exits 0.

## Profiles

Without directory flags, discovery includes `~/.claude`, `~/.codex`,
`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, recognizable `~/.claude*` and `~/.codex*`
profiles, [OpenCode](#opencode)'s data directory and the
[Antigravity](#antigravity) CLI's directory. Codex includes archived
sessions; Claude includes nested subagents.
T3 instances are included from `~/.t3/userdata`, an existing `~/.t3/dev`,
and `$T3CODE_HOME/userdata`. Repeatable `--claude-dir`, `--codex-dir`,
`--opencode-dir`, `--antigravity-dir` and `--t3-dir` flags select only those roots across every
harness. `--t3-dir`
takes a state directory containing `settings.json` and optionally `statev2.sqlite`. `--details` shows every discovered root's selection. A missing or
inaccessible explicitly selected root fails the run. Missing default roots do not.

The report gives each setting, tool, skill or MCP server one line per settings
file that owns it, combining every profile that file controls. Native Claude
Code and a T3 instance that read `~/.claude/settings.json` share its lines:
their requests, costs and uses are added together, each source's history
replayed on its own, and the line recommends the value with the lower total.
Claude's and Codex's files, each other home, a T3 instance's own settings, and
each `--ssh` host's files stay separate lines. Ownership is per setting: a T3
instance whose own setting decides fast mode, effort or the compaction window
gets its own line for that setting while sharing the native file's other
lines. A setting a shell variable, a project, local or managed file decides,
and every setting of a disabled T3 instance or one whose settings could not
be resolved, keeps a line per profile naming it. Two paths that resolve to one
file, such as a symlinked `settings.json`, are one file.

A request is counted once on each line: one copied into several profiles'
histories, or one T3 could not settle between instances, counts once on the
line those profiles share. When those profiles have different settings files,
each file's line for a setting counts it, and
a piece of context gets one line naming every file. A tool, skill or MCP
server's use counts on every line that shares a settings file with the
profiles that recorded it, so no line offers to turn off what one of its
files used.

### OpenCode

An OpenCode profile is a data directory, `$XDG_DATA_HOME/opencode` or
`~/.local/share/opencode` on every platform, and its history is the
`opencode.db` there, or the database `OPENCODE_DB` names when the shell's
OpenCode uses that directory (`:memory:` keeps none). `--opencode-dir` takes
such a directory. Its settings are
the global `config.json`, `opencode.json` and `opencode.jsonc` under
`$XDG_CONFIG_HOME/opencode` or `~/.config/opencode`, merged in that order, and
the file `OPENCODE_CONFIG` names when the shell's OpenCode uses that data
directory. A session's project files are each `opencode.json` and
`opencode.jsonc` from its repository root down to its directory, then the same
files in each of those directories' `.opencode/`, which outrank them. A confirmed
change is written to the global file with the highest precedence that exists,
or a new `opencode.json`, keeping its comments, key order and layout; a change
the file's shape cannot take, such as a key under a value that is no object,
is shown as a step by hand instead. Credentials in the file, anything under
a `headers`, `env`, `environment` or `oauth` key, any API key, each element of
an MCP server's `command` array, and the
userinfo, query values and fragment of any URL in a value, show masked in the
confirm's diff. The `sessions` export, T3's `opencode` instances and
`--ssh` hosts read OpenCode the same way; `audit` does not.

OpenCode's machine-managed `opencode.json` and `opencode.jsonc` files under
`/etc/opencode`, `/Library/Application Support/opencode` or the Windows system
drive's `ProgramData\opencode` outrank every user, project and inline file.
token-max reads those files and never offers an edit that would override them.
It notices macOS's `ai.opencode.managed.plist` and Windows Group Policy's
`HKLM\SOFTWARE\Policies\opencode\Config`, but does not read either source, so
the cache TTL, MCP and skill switches, and subagent model lines they could set
remain unresolved. OpenCode Console workspace configuration is held in the
running process below user configuration, so token-max cannot observe it. The
experimental per-project overlay under `~/.config/opencode/project/` is disabled
in released OpenCode versions.

Every assistant step OpenCode recorded usage for is one request, priced from
its recorded `providerID` and model ID (see [Prices](#prices)); OpenCode's own
`cost` field is never read. A step OpenCode 2.4.4 or later may have recorded at
its context size instead of as billed, on a Claude or Gemini model or a Google
provider, prices only its output, and nothing on a model priced by context tier (see [Replay semantics](semantics.md#opencode)). Its main session and each subagent session it
spawned, such as `explore`, are split as Claude Code's are. Skills, MCP
servers and instruction files are sized from the instructions, skill listing
and Code Mode catalog OpenCode 2 recorded for each session, and judged by their
recorded uses: the `skill` tool's calls, a skill picked with `@` and a skill
message count for a skill, and Code Mode calls for an MCP server. A skill is
turned off with a `{"action": "skill", "resource": "<id>", "effect": "deny"}`
rule appended to `permissions` when a global file orders its permissions there,
since the last matching rule wins, and with `permission.skill.<id> = "deny"`
otherwise. When a rule OpenCode reads later could allow the skill again, an
agent's own `permissions`, a file `OPENCODE_CONFIG` names or a project the
sessions ran in, the skill's line offers no switch. The same applies when
editing the global file would shadow another file's permissions list, or a
later list would replace the edit. An MCP server is turned off with `disabled: true` under
`mcp.servers.<name>`, or `enabled: false` under OpenCode 1's `mcp.<name>`, in
the shape its file declares it; a file may mix both, and `mcp.servers` wins a
name both declare. That switch is the whole offer: the walk offers no removal or
`deniedMcpServers` entry after it. A server a project the sessions ran in
declares, which replaces the global declaration there, gets a line with no
switch, and so do OpenCode's built-in Code Mode namespaces, `automation`,
`browser`, `machine` and `opencode`. A project whose settings cannot be read leaves every OpenCode
switch to the person, and the report's coverage notes name its directory.
Profiles that share a settings file but take different switches get lines of
their own. A subagent model line credits a definition only when the run's
model came through the provider it names. Subagent model lines name `agents.<name>.model`, whose variant (a
`#variant` suffix, or `variant` in its object form) sets the effort, or
OpenCode 1's `agent.<name>.model` and `variant`. Requests OpenCode sent
straight to Anthropic (provider `anthropic`) get an Anthropic prompt cache TTL
line, which replays 5m against 1h and edits
`providers.anthropic.settings.cache.ttl` (see [Cache TTL](#cache-ttl)). An
OpenCode profile's spend counts in the report's totals, but it gets no
compaction window, keepalive, audit or effort line.
See [Replay semantics](semantics.md#opencode) for what each piece assumes.

### Antigravity

An Antigravity profile is the CLI's directory, `~/.gemini/antigravity-cli`, or
the `antigravity-acp` directory of a T3 `antigravity` instance (see
[T3](t3.md)); `--antigravity-dir` takes such a directory. `agy` ignores the
`GEMINI_HOME` variable: 1.5.17 and 1.5.20, checked 2026-11-30, keep the CLI's
state in `~/.gemini` with it set, 1.5.20's `agy changelog` never names it, and
only `agy acp`'s `--gemini-dir` flag moves the directory, so token-max reads
`~/.gemini` whatever `GEMINI_HOME` says. Its history is each conversation's
transcript, `brain/<id>/.system_generated/logs/transcript.jsonl`, and
`conversation_summaries.db` beside them names each conversation's workspace,
which is its `cwd`, and for a subagent the conversation that started it and its
agent, such as `research`. The `sessions` export, T3's `antigravity` instances
and `--ssh` hosts read Antigravity the same way; `audit` does not. Antigravity's
IDE and desktop app, which keep their history under `~/.gemini/antigravity`, are
not read.

Every transcript step that records token counts is one request: each
`PLANNER_RESPONSE`, and each `CHECKPOINT`, which compacts the conversation and
counts as compaction. Only each step's type, index, time, model and counts,
its tool calls' names, and the Markdown file a `read_file` call names are read.
Its model, such as `gemini-4-neon-high`, is split into the model,
`gemini-4-neon`, and the effort, `high`, and priced at Google's catalog entry
(see [Prices](#prices)). A main conversation and each subagent it started are
split as Claude Code's are. For the CLI, the
[`Main-session effort`](#main-session-effort) line names `model` in the
profile's `settings.json`, which `/model` and `/effort` save, and for an
Orchestrator model `orchestrator` beside it, or once `/model` sets its roles,
`orchestrator.planner` and `orchestrator.executor`, which then name the model
too; a T3 instance's line is unknown,
since T3 picks each thread's model. A [subagent model](#subagent-models) line
names the custom agent file whose `model:` tier chose it.

Each MCP server, skill and rule file Antigravity offers gets a line with the
uses its transcripts record and says its cost is unmeasured, since no
transcript records the prompt that carried it; none gets a verdict or a switch.
Each line names what adds it: the setting that declares a server, a skill's
`SKILL.md`, or the manifest or plugin that adds a skill or rule file found
elsewhere.

What `agy` loads as of 1.5.20 is read from these places, where a customization
root holds `skills/`, `rules/`, `agents/` and `plugins/` folders and the
`skills.json`, `rules.json`, `agents.json` and `plugins.json` manifests beside
them:

- The Gemini directory, `~/.gemini` or a T3 instance's `--gemini-dir`:
  `GEMINI.md` and `AGENTS.md` in it and in its `config/`, which
  is a customization root, with `config/mcp_config.json`; `antigravity-cli/skills`;
  the profile's `builtin/skills` and `builtin/plugins`; and `~/.agents/skills` followed by
  the legacy `~/.agent/skills`, the user's cross-tool skills, unless the Gemini directory or the profile offers a
  skill of that name, wherever its manifest lists it from.
- Each directory from a conversation's workspace up to its repository's root:
  `GEMINI.md`, `AGENTS.md`, and the customization roots `.agents/`, `.agent/`,
  `_agents/` and `_agent/`.
- Each enabled plugin: its servers, and its own `skills/`, `rules/` and `agents/`
  folders and their manifests. A plugin whose `plugin.json` (or
  `.antigravity-plugin/plugin.json` or `.gemini-plugin/plugin.json`) declares
  an Agent Plugins `$schema` declares its servers in `mcp.json`, and Antigravity's
  own fields for them in `com.google.antigravity/mcp_config.json`; any other
  declares them in `mcp_config.json`.

A manifest's `entries` each name a directory whose items directly inside it
load, or one item, or only the nested items its `include_only` names, less
those its `exclude` names; `inherits` takes another manifest's entries, each
read once. A path starting `~/` is in the user's home, and a relative one is
under the manifest's directory, or in a workspace's own manifest, the directory
holding its customization root, else the repository's root. A workspace's
manifests and plugins load nothing that resolves, through `../`, an absolute
path or a symlink, outside its repository's root, or its workspace outside a
repository, and one that doesn't parse loads nothing, as Antigravity ignores
it, while a malformed file in the Gemini directory fails the scan. Rule files are
`GEMINI.md`, `AGENTS.md` and each other Markdown file whose frontmatter
`trigger` is `always_on`, `model_decision`, `glob` or `manual`; a file reached
through two paths, such as a symlink, is one rule. Custom agents, Markdown
files whose frontmatter has a `name`, are found for the model settings but get
no line. An `mcp_config.json` server that is `disabled` gets no line, even with
tools cached, except under `--defaults`, though it still owns its tools' names,
so another server whose name prefixes its own isn't credited with them; and a
server's line names the tools its `tools.<tool>.eager` sends in every prompt
rather than loading on use, among its `enabledTools` when it lists them.

A server's uses are its `mcp_<server>_<tool>` calls, including those whose tools
Antigravity cached in the profile's `mcp/` with no setting declaring it, as T3
Code's `t3-code` is. When a server has a tool cache, the call must match a
tool in it. A skill's uses are `read_file` calls on its `SKILL.md`. An
`always_on` rule file's uses are the window's conversations it applies to now,
every one for the Gemini directory's and its plugins' and those in the
workspace for a workspace's, with no date, since the file's history is not
kept; a `model_decision` rule file's are `read_file` calls on it; and a `glob`
or `manual` rule file's are unrecorded, since no transcript records when one
loads. A plugin is enabled unless `plugins.<dir>.enabled` in
`config/config.json` turns it off or, with no entry there, its manifest ships
it `disabled`; `--defaults` reads no `config.json`. The Gemini directory here is the
parent of each path the directory was selected by, before any symlink to it is
resolved, and a skill or rule file read through either spelling of its path
counts. Only names, paths, manifest entries and frontmatter `trigger`, `name` and
`disable-model-invocation` values are read, never a rule's, skill's or agent's body. The
`sessions` export reads none of these files. Its cache lifetime is not
replayed, so its spend counts in the report's totals but gets no cache TTL,
keepalive or effort line. Its compaction threshold gets a
[compaction window](#compaction-window) line. See
[Replay semantics](semantics.md#antigravity) for what each piece assumes.

## Prices

Each build bundles a snapshot of `https://models.dev/api.json`, keeping every
provider and model with only the fields pricing reads, plus each model's context
window, which resolves a percentage compaction threshold, and prices with it
without reaching a network; the report's footer names the day it was fetched,
as `Prices: bundled from https://models.dev/api.json (2026-11-30).`, and
`--details` its exact time. The binary holds no HTTP or TLS client, and
`just zero-network` checks on Linux that `doctor`, `vibes`, `sessions` and
`audit` open no IPv4 or IPv6 socket. `--prices-file FILE` prices with a
models.dev catalog of your own instead, such as a newer download of
`api.json`, and the footer names the file and its modification date. A file
that can't be read or isn't a valid catalog fails the run. `just prices`
refreshes the snapshot, which the release checklist runs before each release.

A refresh keeps every provider and model the bundled snapshot prices and the
new fetch lacks, so a transcript that used a retired model stays priced. The
row keeps its last known rates and moves to `src/prices/retired.json`, dated by
the fetch time of the snapshot it came from. A model models.dev lists again
leaves `retired.json` and is priced at its fresh rates; if it leaves again, it
returns with those newer rates and date. The refresh marks retired rows
deprecated, so they price replays but no model recommendation picks them.

A refresh fails, naming each change, when compared with the bundled snapshot
a whole provider vanishes, more than a tenth of the rows models.dev listed last
time vanish (the error lists them), or a rate above zero becomes zero. A genuine upstream change
passes once `src/prices/accepted.json` names it, so the refresh's diff shows
each acceptance:

```json
[
  {"provider": "ai21", "change": "removed"},
  {"provider": "baseten", "model": "some-model", "change": "zeroed"}
]
```

An entry without `model` covers the whole provider. An accepted removal is not
retained; rows the provider retired earlier stay. An accepted zeroing replaces the
old rate. An entry that matches no change in the fetch fails the refresh, so
empty the list before the next one.

A Claude request that records no provider is priced at the catalog of the
provider its profile sends requests to: Amazon Bedrock's for Bedrock or its
Mantle endpoint, the cloud's own for Google Cloud's Agent Platform or
Microsoft Foundry, and Anthropic's otherwise, including Claude Platform on AWS
and Claude Models on Google Cloud. That provider is read from the profile's
settings file, the shell, managed settings (taking precedence), and the current
project and local overrides at each recorded working directory; unreadable
project settings or a project provider override under unresolved T3 settings
leave that directory's catalog unknown.

A Codex request through a custom provider, one whose ID neither the catalog
nor the bundled snapshot lists, such as an OpenAI-compatible proxy, is priced
at the `openai` entry of its model as a labelled OpenAI API equivalent; a model
`openai` lacks stays unpriced. A provider models.dev lists, such as `azure` or
`openrouter`, is priced only at its own entry.

An OpenCode request is priced only at the catalog entry of the provider and
model it recorded, such as `opencode`, `opencode-go` or `anthropic`; a model
that provider's catalog lacks stays unpriced, even when another provider
lists it. OpenCode records no service tier, so every request is priced at the
standard rate, and one cache-write count without its lifetime, so writes are
priced at the catalog's cache-write rate, Anthropic's 5-minute one.

An Antigravity request on Gemini is priced at the `google` catalog entry of its
model with the effort suffix removed. One on Claude or GPT-OSS is priced at the
`google-vertex` catalog, Google Cloud's, which lists `claude-sonnet-5-5` as
`claude-sonnet-5-5@default` and `gpt-oss-120b` as `openai/gpt-oss-120b-maas`.
A model its catalog lacks stays unpriced. Antigravity records no service tier,
so every request is priced at the standard rate. Gemini's implicit cache bills
reads and no writes, so its uncached input is priced as ordinary input.
Claude's cache bills writes, which Antigravity doesn't record, so all of a
Claude request's uncached input is priced at the 5-minute cache-write rate, an
upper bound only if Antigravity asks for the 5-minute cache. When a model's
catalog lists no cache-read price, as Google Cloud lists none for GPT-OSS
120B, the cache reads Antigravity records for it are priced as input. A
request whose step records no model is priced at its conversation's model only
when that model is a Gemini one, it read the conversation's cache, and every
earlier request in the conversation ran that one model, by its record or by
this same rule, with no skipped line among them, since Gemini caches per
model; otherwise it stays unpriced.

## Plans and API prices

token-max is written for people on a Claude or ChatGPT plan. No provider
publishes a plan's limits in tokens or dollars, so it measures with public API
prices, the closest public measure of what a request uses of those limits, and
the report's first line says so. It never reads which plan a profile is signed
in to, so a fact that differs by plan is stated conditionally, as in "on a
Claude plan", except where `doctor` asks (see [How a profile pays](#how-a-profile-pays)).

What the providers document, checked 2026-11-14:

- Claude Code's [costs page](https://code.claude.com/docs/en/costs#why-usage-climbs-in-a-long-session)
  says a cached re-read draws plan usage at the cached token rate, and that
  cache misses, compaction, subagents and background requests all draw on it.
  OpenAI's [Codex pricing](https://learn.chatgpt.com/docs/pricing) says model,
  context, reasoning, tool use and caching all affect usage, and prices its
  credits per token with the API's split of input, cached input and output.
  Neither says how much of a limit a token is.
- Past a Claude plan's limits, [usage credits](https://support.claude.com/en/articles/11145838-use-claude-code-with-your-pro-or-max-plan)
  are billed at standard API rates, so there the dollars are the charge.
- Claude Code's `/usage` shows a Claude plan's own usage bars and a breakdown
  of what counted against them on this machine. token-max adds what other
  settings would have cost, replayed over the same sessions.

Where a provider documents a rule that API prices alone don't show, the line's
evidence under `--details` states it before the setting that changes it, and
the list ends with the source. Fable weekly use is the exception: its rule is
a [`vibes`](#vibes) card, shown when the window holds a Fable request:

| Line | On a plan |
| --- | --- |
| Main-agent prompt cache TTL, while unset | Claude Code [requests 1h](https://code.claude.com/docs/en/prompt-caching#which-ttl-each-request-gets) for the main conversation on a Claude plan within its included usage, and 5m once usage credits or an API key pay for it. When `doctor` asked how the profile pays, the line shows that default, such as `1h (default)`, and prices against it alone. Otherwise token-max can't tell which applies, so the line shows `unset` and names both. When the replay picks a winner, setting it is the cheaper choice either way, so the line recommends `unset -> 1h` (or `5m`) and `doctor` offers to set it; it shows the replay's gap as "saves up to", saved only while the other default would apply. |
| Claude fast mode | A Claude plan [pays fast mode only from usage credits](https://code.claude.com/docs/en/fast-mode#requirements), at its API rates, even with plan usage left. Recorded Opus 4.8 and 5.x and Fable 5.2 fast iterations are priced at twice standard. Opus 4.8 no longer activates a saved `fastMode` preference, and Fable needs `/fast`; current-setting estimates keep those requests standard. |
| Codex fast mode | A ChatGPT plan [counts Fast against included usage at 2x Standard on GPT-6.2 and GPT-6.3 Astra (2.5x on GPT-6 and GPT-6.1) and Ultrafast at 6x on GPT-6.2 (8x on GPT-6 and GPT-6.1; GPT-6.3 Astra has no Ultrafast)](https://learn.chatgpt.com/docs/pricing), and bills credits at 2x for Fast and, for Ultrafast, 3x through 2027-02-28 then 6x on GPT-6.2 (6x on earlier models). The API premium priced is the [documented API rate](semantics.md#speed-controls-and-premiums), which can be lower, so included usage can draw faster than it shows. |
| Prompt suggestions | Claude Code [skips them](https://code.claude.com/docs/en/costs#background-token-usage) while a plan is near its usage limit, which the estimate, run on every eligible turn, cannot see. |
| Fable weekly use | Anthropic [caps Fable models](https://support.claude.com/en/articles/15424964-claude-fable-models-on-your-plan) at up to half the weekly usage limit on Max, Ultra and Team and seat-based Enterprise premium seats, drawing it faster than other models, runs them on usage credits on Pro and Team and seat-based Enterprise standard seats, and bills them at API rates on usage-based Enterprise. The line shows weekly API-price spend and no share of the cap, as [Fable weekly use](#fable-weekly-use) explains. |
| Codex compaction window, turn-end compaction and keepalive pings | ChatGPT credits [charge cache writes as ordinary input](https://learn.chatgpt.com/docs/pricing), while API prices from GPT-5.6 on charge 1.25x for a 30-minute write, so a replay that trades writes for reads can come out differently on credits. |

Every other line's dollars are API prices with no documented plan rule beside
them.

### How a profile pays

On a terminal, before the report, `doctor` asks how each Claude profile on the
Anthropic API pays, on this host and then on each `--ssh` destination in the
order given: a Claude plan, or an API key or usage credits. It asks once per
profile root that has transcripts, including one T3 Code shares, and skips
profiles under a cloud provider, whose default is 5m. A
destination's profile is named after its host, as in `devbox:~/.claude`.
Answer `p`, `a` or `s` to skip. A plan answer prices the main-agent TTL
against 1h and an API answer against 5m, in its line, the comparison with the
defaults and `--defaults`. A skip, end of input, which skips every later
question, or a run without a terminal keeps naming both defaults. Nothing is
stored: the next run asks again, so a profile that changes how it pays is
never priced from a stale answer.

`--billing` answers instead, on a terminal or off one, for `doctor` and
`vibes`, and then no billing question is asked. `--billing plan` or
`--billing api` answers for every profile; `--billing PROFILE=plan` or
`PROFILE=api` answers for one, and is repeatable. `PROFILE` names it as the
question would, such as `~/.claude` or `devbox:~/.claude`, by its full path
after a destination's name, or on this host by any path that resolves to it.
A named answer wins over the one for every profile, and a profile neither
covers is left unknown, as a skip leaves it. A `PROFILE` that names no
profile the question would be asked about, on any host, fails the run with
exit `2` before any report.

An answer holds only where every recorded project of the profile resolves the
same default. A project whose settings send its requests to a cloud provider defaults to 5m under the same unset setting, so under a plan answer the
profile's main default goes back to unknown: the line names both defaults and
offers to pin the replay's winner, which outranks both.

A plan's requests past its included usage are paid with usage credits and get
5m, and the transcripts don't mark which ones those were. A plan answer prices
them at 1h too, and the line and its `--details` uncertainty say so.

## Window

`--since YYYY-MM-DD` means midnight UTC. ISO instants must include a timezone.
`doctor`, `vibes`, `sessions` and `audit` also accept positive whole hours or
days ago, such as `24h`, `7d`, `14d` or `30d`. A day is 24 elapsed hours.
For SSH runs, the coordinating host resolves the bound once and sends that
instant to each destination.

Without a bound, each Claude bucket starts at its latest observed write-TTL transition,
or the available history when no transition is recorded. A transition can also be
a billing or agent-policy change. Reports label today's settings applied to
history and do not invent historical settings. Recommendations name the owning
setting or environment override.

## Exit codes and unreadable lines

When a downstream reader closes stdout while a report or export is being
written, token-max returns the exit code it already computed without a
diagnostic. A `doctor` report that recommends a change still exits `1`.

`vibes` exits `0`, or `2` for a failed scan, unreadable or invalid `--prices-file`, invalid argument or
cancellation: advice never sets an exit code, in `vibes` or in `doctor`.
When `doctor` walks through the changes on a terminal, it exits `0`, or
`2` for a failure or cancellation. Otherwise its exit codes are `0` for no applicable
change, `1` for a recommended setting or feature change (with
[`--check`](#without-questions), one among the lines shown), and `2`
for a failed scan, unreadable or invalid `--prices-file`, invalid argument, or cancellation. A failed run emits no
success report or partial recommendations. Invalid selected usage fails with only
a file and line. Complete lines that are not JSON objects, which harnesses leave
after crashes and concurrent writes, are skipped and counted in the report;
their usage counts as missing, and each one counts as an unpriced request in
that profile's comparisons. Unterminated final lines are deferred, and
`--details` counts the files that had one.

An unreadable line does not by itself keep an unused tool, skill or MCP server
from being recommended off. It holds the recommendation back, as an advisory,
in two cases. Its bytes name the feature as a call records it, such as
`mcp__server__tool` or a skill's name (any case), or a Codex completion's
`"server"`, after decoding JSON escapes like `\u0041gent`; a mention in prose
counts too. Or its transcript has a tool
result whose id matches no parsed call, in the parsed records or in the
unreadable lines: a crash can cut a record off, leaving no name to search, and
every call that ran leaves a result, so such a result shows a call is missing.
That second case cannot say which feature the call used, so it holds back every
never-used feature that transcript's profile carries. One miss is accepted: a call cut
off inside its name whose client died before writing its result counts as
unused, though it may have run; `--details` says so on its skipped-lines line
and on each red row beside unreadable lines. A deferred line always holds back the
recommendation. Only hashes of the names and ids are kept, in memory and in the
[scan cache](#repeat-runs), never the text.

## Reading the report

The default report opens with a header line saying what was read and what it
cost at API prices, the headline counting the changes, the line summing what
they save together, and the [savings against the
defaults](#savings-against-the-defaults). One dim line then counts what was left
out or assumed: T3 states whose machine policy couldn't be read, which may move
history homes outside the scan (always so on Windows), unsupported T3 instances, T3 instances its settings name whose
history home doesn't exist, such as one on an unmounted volume, unattributed or removed T3 requests,
requests with no recorded usage, unreadable lines, Claude Code or Codex project
settings files that couldn't be read or parsed, and requests priced at an
assumed service tier, such as "Left out or assumed: 2 unsupported T3 instances,
12 unreadable lines. --details says why." It is left out when there is nothing
to count. When a figure carries a `~`, one more line says what it assumes, and
on a terminal a legend names the dots. `--details` replaces the count: before
the headline it names the profiles read, each T3 state and its coverage, what
the prices mean and each count with its reason, and after the savings against
the defaults it says what each percent is of and which features the rules
recommend off.

Then the report gives every setting and feature one line. Each line names its verdict, the
setting or feature, its current value (and the value to change to, for a
change), what it saves per 30 days or costs over the window, that figure's
share of this host's spend (every host's under `--ssh`), the profile when several were read, and the
setting that changes it. A section's row names the settings its members
change, such as `skillOverrides.*`, and `--details` lists each member under it.

The report ends with the edits its changes name, so the lines above stay one
row each: an `EDITS` section per settings file, named as `host:path` under
`--ssh`, with one line per key. A list's added members share one line with
their count, such as `permissions.deny += ScheduleWakeup, ReportFindings (2)`,
and settings under one parent set to one value share one too, such as
`skillOverrides.{a, b} = "off" (2)` for two skills turned off. `--details`
shows each edit's exact JSON or TOML instead. Steps to take by hand, such as
one a shell variable would override, follow in a `STEPS BY HAND` section,
named after its host under `--ssh`, each naming its line and why token-max
can't take it.

Every line is measured: replayed or priced from your own transcripts at public
API prices, or marked unknown where they can't price it. No verdict rests on
anyone's preference or on a provider's advice alone.

Advice that the transcripts can't price, such as a provider's guidance, is no
part of this report: [`token-max vibes`](#vibes) shows it, and `doctor` only
offers to.

The lines come in two groups. `CHANGES` come first: every line recommended
(red, exit 1) or worth considering (yellow, exit 0), ranked together by what
they save per 30 days, biggest first, with those whose saving was not
measured after the rest. A feature turned off saves what it cost, assuming
nothing else changes. `EVERYTHING ELSE` follows, ranked by what it costs,
biggest first, with lines whose cost is unknown or that have no figure after.
When several profiles were read, each line also names the settings file that
owns it, or the profile when no file does (see [Profiles](#profiles)); a
section's row names every file its members' lines name.
Changes the walk would ask as one question, a [section](#applying-changes), share one
row: its heading, how many changes it holds and the value they move to, such
as `19 -> typed only`, what they save together with its `~` and margin, and the
strongest member's verdict. A saving that holds only under one default, such
as an unset main-agent cache TTL's, stays apart, such as `saves ~$12/mo + up
to $30/mo`. `--details` lists each member under its section's row. A change
only taken by hand keeps its own row. Everything else shows one row per kind
of feature, such as tools, skills, MCP servers, MCP tools, subagents or
instruction files, and one per setting across profiles, such as fast mode:
its name, how many of its lines got each verdict, such as `31 kept, 4
unknown`, what they cost together, `at least` when one's cost is unknown, the
largest alone, also `at least`, for one setting's lines in several profiles,
which can price the same requests, the
strongest verdict, and the first three profiles or files and first two
settings that change them, with a count of the rest. A kind or setting with one
line shows that line. `--details` lists every line under its row, each naming
its own value, figure and setting. The headline counts both kinds of change. The line under it sums what they
save together, as the walk's running total would if every change were
accepted, such as "Together, these changes save about $40/mo, 9% of this
host's spend; overlapping changes may save less", since each saving holds
every other setting constant. A dot's color carries the verdict:
red, yellow, green for a value already at its recommendation, and a dim hollow
dot for no verdict, either for lack of evidence or because nothing can be set.
Without color a word replaces the dot: `change`, `consider`, `keep`,
`unknown` or `info`.

Every percent is of this host's spend over the window at API prices (with
`--ssh`, of every host's spend together): every request it recorded, shared
histories counted once. A cost's percent divides
its total by the host's, since a profile's history lies within the host's
window; a saving's compares its monthly rate with the host's. When some
requests could not be priced, each profile's spend is extrapolated from the ones
that could, its 95% margins combined in quadrature since the profiles are
separate samples, and the title shows it as `~$9,392 ± $4.72`. An unpriced
request is never extrapolated below what it is known to cost, such as its tokens
beside an unknown server fee. A profile that priced none of its requests adds
only its known part, a lower bound, shown as `~$9,392 ± $4.72 plus at least
$120`, so a share can read high, and every percent of such a spend says so where
it is printed: it reads `~3%`, and a note under the headline says what the mark
means. The mark claims no bound in either direction. Even when the rest of the
spend is priced in full, the replay prices some requests at an assumed service
tier and models some figures, such as session recaps, so the true share can
still exceed one taken from a lower bound.
A percent that would pass 100%, which only such a lower bound, an
extrapolated figure, or a sum of overlapping savings can give, is left out;
the line still ranks by it.

A `~` marks any figure extrapolated over requests that could not be priced, such
as a saving of `~$3,270/mo ± $410`, followed by its 95% margin of error under the
assumption that the unpriced requests resemble the priced ones. A figure priced
in full has neither. Costs read the same way: what a tool, skill, MCP server,
subagent type, main-session effort or Fable week cost is extrapolated from its
own priced requests to all of them, such as `~$2,880 ± $40`, and one with no
priced request is unknown. A line summing pieces of context, such as System
prompt and core tools, adds their margins, and reads `at least` only beside a
piece none of whose requests could be priced. The walk's and `--defaults`
headline's totals add their changes' margins, since savings from overlapping
requests can err the same way.

Comparisons between setting values are per 30 days at the window's rate; what
features and context cost, and how often they were used, are totals over the
whole window.

`--details` puts each line's evidence under it: what the replay held constant,
such as the same sessions, and what it could not measure, such as the detail a
smaller compaction window or idle summary loses, then the setting that changes
it. A line
without enough evidence says why there, such as no request with recorded usage
to compare; a line extrapolated over unpriced requests names the share measured.
Unresolved current ownership gives
no verdict and does not cause exit 1. The list then cites its sources, and the
evidence cards follow.

Features sent with every request, such as a tool, MCP server or skill, show what
they cost and how often they were used. One never used is recommended off,
whatever it cost. One that cost more than `--max-cost-per-use` (default $1) per
use is worth considering off, an advisory that exits 0; the rest are kept. An
unused one stays an advisory when the window cannot rule out a use: it was first
sent after the window began by every source of its line, an unreadable transcript line names it or may be
a cut-off call (see [Exit codes and unreadable lines](#exit-codes-and-unreadable-lines)),
a transcript was still being written, or, for a Codex skill, its uses are only
partly recorded. A Claude skill's uses count only the model's own calls, because hiding it
with `skillOverrides` set to `user-invocable-only` still lets you type `/name`.
Skills synced from claude.ai share one line, since only `syncClaudeAiSkills`
turns them off in settings, and that also removes typed uses, so those count.
Codex skills have separate listing-cost lines by absolute `SKILL.md` path,
with requested uses and confirmed file loads distinguished. Disable one with
`[[skills.config]]`, its `path`, and `enabled = false` in `config.toml`; this
also removes explicit invocation. Same-named copies are flagged even without
prices, with one copy retained. Repeated discovery of the same path needs the
redundant source removed. Zero observations do not prove nonuse, and listing
cost is not promised savings: Codex can backfill the freed catalog space.
Auto memory, Claude Code's `MEMORY.md` and system prompt section or Codex's
memory summary, is judged as a skill is, with each memory file read back or
written as a use: on and never used is recommended off, and above
`--max-cost-per-use` per use worth considering off. Its line shows the total
cost of the loaded memory, the memory files read back and the writes, and how
often it was read or written. A total that leaves out what could not be priced,
such as Codex's extraction and consolidation, proves neither that memory was
free nor that it stayed under the limit per use, so those lines and one that
may be on because a Codex setting such as a `--profile` selection is not
recorded give no verdict, as do lines whose price depends on a service tier a
request that carried or wrote memory did not record. A transcript line that could not be read could hold a
read or write, so memory with none recorded is then only worth considering
off. A profile with memory off shows it as kept.
Claude plugin, added-directory and MCP skills, which `skillOverrides` does not
reach, and the system prompt, core tools such as Bash and Read, and the skill
and subagent lists have no measured switch, so their lines give no verdict. A
signed-in Claude Code 2.1.358 probe established the synthetic server's
Skills-extension handshake, but `--print` did not load MCP skills and an
isolated interactive profile stopped at first-run setup. The effect of
`Skill(docs:deploy)`, `Skill(mcp__docs__*)` and `mcp__docs` on the model-visible
skill listing remains unmeasured, so token-max leaves Claude MCP skill rows
standalone with no control, verdict or saving. OpenCode's `mcp.<name>` or
`mcp.servers.<name>` server switch covers a `<server>:<skill>` line when
the request's profiles agree on the server declaration. An unrelated skill
with the same prefix keeps its own permission.
A switch is an edit such as `"enableArtifact": false` or a bare tool name added
to `permissions.deny`, which `doctor` offers to make (see
[Applying changes](#applying-changes)). `--details` lists every piece,
including those no longer sent.

A run with no histories or no requests in the selected window gives a next step;
no applicable changes does not imply complete visibility or optimal settings.

### Harness upgrades

Some settings need a newer Claude Code, Codex, OpenCode or Antigravity than the profile's latest
session ran: the cache TTLs Claude Code 2.1.242, the idle compaction toggle
2.1.290 (2.1.314 without the server flag that earlier versions needed), a
per-model compaction window 2.1.288 (2.1.304 for a `k` or `m` suffix), a
`deniedMcpServers` entry 2.1.0 to 2.1.330 by the server's kind,
`CLAUDE_CODE_SUBAGENT_EFFORT` 2.1.316,
`CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES` 2.1.318, Opus 5.6 and Sonnet 5.6
in 2.1.354, Codex's turn-end
compaction threshold 0.156.0, OpenCode's Anthropic prompt cache TTL 2.2.0, and
Antigravity's `AGY_CLI_AUTO_COMPACT_OVERRIDE` 1.5.15,
the release that applied it to every model. Antigravity's version is the one
its newest log in the profile's `log/` records, since its transcripts record none. When the version is the only thing
holding a verdict back, its line keeps its unknown mark and exit code, and the
line under it says which version the setting needs, which version the latest
session ran, and to upgrade. `vibes`' window cap, main-session default and
subagent default cards and a step by hand to block an MCP server say so too,
as does its OpenCode upgrade card for OpenCode 2.3.2 on GPT-6.2 and later. token-max never upgrades a
harness itself. A version the session didn't record, or one that isn't plain
digits, still holds the setting back but advises no upgrade and names no
command, since that release may already meet it: a `doctor` line then gets no
upgrade line, and a card or step by hand that explains the wait calls it "an
unrecorded version" or "a version token-max cannot read".

Every check reads one rule for which version a settings file's next session
runs. Each install that reads the file is judged by its own latest request,
from all of the profile's history, not only the `--since` window (Codex's
earlier records are not attributed to a T3 instance, so Codex reads the window
alone), and from every project, since a project's own setting doesn't change which binary
runs. Claude Code's interactive clients (`cli`, `claude-vscode` and
`ssh-remote`, main agent or subagent) and `claude -p` (`sdk-cli`) are one install, the one an upgrade
reaches. An Agent SDK app, remote session or MCP client on the same file pins
its own Claude Code, which `claude update` doesn't reach, so each such client
counts as an install of its own. On a native Claude profile, a request that
recorded no client takes the one client the rest of its session recorded.
Otherwise it counts toward the interactive install, below any request that
names its client, and advises no upgrade while it is the latest. Codex,
OpenCode and T3 have one install each, so their latest request counts whatever
client it recorded. OpenCode
records the version that created a session, so its latest is the session
created last, not the latest request. The setting applies only when every
install meets the version it needs. A pinned client that is too old holds the line
back, even when the interactive install ran later, and the line then advises
no upgrade, since upgrading the interactive install alone would still leave
it held back. The idle compaction toggle, which only an interactive client
runs, counts interactive installs alone. A T3 instance's own requests and
every Codex and OpenCode request, whatever its provider, count as the
profile's install.

It names an upgrade command only when it knows how the harness was installed:
`claude update` when Claude Code's state file records a native install
(`"installMethod": "native"`). An npm, Nix or Homebrew install, Codex, OpenCode,
Antigravity, and a T3 instance, which runs the binary its settings name or `claude` or `codex`
on its own PATH, get the version alone. A version gate that explains a past
request, such as which model a built-in Explore ran on, uses that request's
own version and advises nothing.

## Savings against the defaults

Under the headline and its total, one line sums what this host's current settings save
against each harness's defaults, such as "Compared with defaults,
your settings save about $945/mo, 2% of this host's spend". Every line whose
setting differs from its default gets a note under it naming the default and
what the current value saves against it, such as `default 5m, saves $410/mo`,
or `costs $12/mo more` when the current value costs more. The line shows on
every run, including one with nothing left to change, and reads "No
setting was found to differ from its Claude Code, Codex, OpenCode or Antigravity default." when none
differs. A line whose current value is unknown gets no note, and that
sentence does not claim it matches its default. On a terminal the same line
also opens `doctor`'s walk, under its header, before the first question.
With `--ssh`, the one report adds every host's savings before rounding into
one such line, each percent of the hosts' spend together.

Each saving is priced like its line's own comparison, holding every other
setting at its current value, so the sum adds savings that may count the same
requests and says that overlapping settings may save less. A saving that
holds only for one of two possible defaults is summed apart as "up to", and
one that cannot be measured is counted, never priced at zero.

| Setting | Default | What the current value saves |
| --- | --- | --- |
| Subagent prompt cache TTL | 5m | The TTL replay's gap, when the line has a verdict; otherwise not measured. |
| Anthropic prompt cache TTL (OpenCode) | 5m | The TTL replay's gap, when the line has a verdict; otherwise not measured. |
| Main-agent prompt cache TTL | 1h on a Claude plan within its included usage, 5m on usage credits or an API key; 5m under a cloud provider | The replay's gap as "up to", saved only while the default would be the other value; against the answered default alone when `doctor` asked [how the profile pays](#how-a-profile-pays); under a cloud provider, the replay's gap against 5m. "Up to" savings and costs are bounded apart, never netted. |
| Compaction window | The model's tuned window (see [Compaction window](#compaction-window)), Codex's per-model limit, or the threshold Antigravity's server sends | Not measured: a window smaller than the default can't be replayed at the default, since the detail its summaries dropped is gone. |
| Turn-end compaction | Off | Not measured: a threshold in force can't be replayed off, since the detail its summaries dropped is gone. |
| Idle compaction | On | The on and off replay under the current settings. |
| T3 idle compaction | `onReturn` | The difference between the two modes' replays. |
| Fast mode | Off | The measured premium, as a cost. |
| Background generation | On | Not measured: its requests are estimated only where it runs. |
| Auto memory | On for Claude Code, off for Codex | Codex memories on cost what the line measured; Claude Code's off is not measured. |
| Main-session effort | The model's own level | Not measured: a different effort changes the output. A `maxEffortLevel` that lowers the default counts as a difference. |
| Bash, MCP and Codex tool output caps | 30,000 characters, 25,000 tokens, Codex's built-in limit | Not measured, as their lines say. A cap set to its default counts as the default. |
| A tool, skill or MCP server turned off in the profile's settings file | On | Estimated: what it cost per request while it was still sent, over every request its line made in the window. |

A tool, skill or MCP server is off when the profile's own `settings.json`,
`config.toml` or global OpenCode config turns it off: `"enableArtifact": false`, `"enableWorkflows":
false` or `"syncClaudeAiSkills": false`, a bare tool or `mcp__server` name in
`permissions.deny`, or a `skillOverrides` value
other than `on`,
`features.apps = false`, an MCP server's `enabled = false` or a tool in its
`disabled_tools`, a `[[skills.config]]` entry with `enabled = false`, or
OpenCode's `permission.skill.<id> = "deny"`, a `permissions` deny rule,
`mcp.servers.<name>.disabled = true` or `mcp.<name>.enabled = false`. It
gets its own `info` line, showing `off` or `typed only`, and its saving is an
estimate. When no request in the window carried it, the saving is unknown,
never zero, and so is a Codex catalog skill's, since removing one can backfill
the catalog. A switch set after the latest request, such as one the walk just
wrote, counts as off too, so the next run neither offers it again nor drops
its saving, and an MCP server's switch counts for its tools too. A switch that
a file outranking the profile's sets otherwise adds no line: the feature's own
line says what it costs. Any outranking file that sets it otherwise counts,
even when a file above that one sets it off again, so in that case doctor
may offer the switch again rather than call a feature off that might still
be on.

## As a default user sees it

`token-max doctor --defaults` prints the report a user with no settings files
would get on this host's own transcripts. Every user, project and local
Claude Code, Codex and OpenCode settings file, Codex's named profile files,
Antigravity's `config/config.json` and `settings.json`, T3 Code's
`settings.json` and the shell's setting variables, such as
`CLAUDE_CODE_PROMPT_CACHE_TTL`, `OPENCODE_CONFIG_CONTENT` and
`AGY_CLI_AUTO_COMPACT_OVERRIDE`, read as unset, so each setting is at its
documented default. Managed and system policy (`managed-settings.json`,
`/etc/codex/config.toml`, `/etc/codex/requirements.toml` and OpenCode's machine
managed config directory) still apply, since a user can't change them. For every Claude Code check, a nonempty
`remote-settings.json` in the profile replaces `managed-settings.json`.
The scan skips the replaced file, even if malformed. An unreadable or empty
cache leaves the file in place. The cache may be stale, so settings it
names stay unknown. For example, a cached switch counts as neither turned
off by policy nor restored by `--defaults`.
What says where each CLI keeps its files stays:
`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `T3CODE_HOME`, `XDG_DATA_HOME`,
`XDG_CONFIG_HOME`, `OPENCODE_DB` and each T3 instance's home.
So does where its requests went, which sets their prices:
`CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_MANTLE`, `CLAUDE_CODE_USE_VERTEX`,
`CLAUDE_CODE_USE_FOUNDRY`, `CLAUDE_CODE_USE_ANTHROPIC_AWS` and
`CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD`, from the shell or a settings file's `env`, and
Codex's `model_provider` and `model_providers`. Claude Code pricing applies
the current project and local overrides for each recorded working directory,
with managed settings taking precedence. Unreadable project settings or a
project provider override under unresolved T3 settings leave the catalog
unknown. The historical endpoint is unknown.
Each MCP server a Codex file declares stays declared, without its `enabled`,
`enabled_tools` or `disabled_tools`, since a server is something installed
rather than a setting's value. So does each server an OpenCode global or
project file declares, without its `enabled` or `disabled`. A switch an OpenCode
project file leaves off, as OpenCode resolves its files (a later declaration
of a server replaces an earlier one whole, and a skill's permission is read over
the profile's global files and then the project's, so a global rule can still
allow it), belongs to the profiles that ran sessions under it. A server or
skill line names that file when it is the only project file turning the
feature off in every directory the line's requests ran in; otherwise each
file's switch is a line of its own whose cost on is unknown. A global file's
switch for a feature on such a line adds no line of its own. A project whose
files can't be read names no switch, and the coverage notes name its
directory. A T3 thread's model selection is T3's
default, so fast mode is off.

The header ends `as a default user (--defaults)`, and `--details` says under
it what was pretended away. Every check then runs as it would for that user,
and the headline counts the
changes they would make. The line under it sums what those changes save from
the defaults, as the walk's running total does, and says overlapping changes
may save less; the [savings against the defaults](#savings-against-the-defaults)
line would only restate that everything matches, so it is left out.

One rule decides whether each tool, skill or MCP server is on, before any
verdict. One that managed or system policy turns off stays off, whatever the
latest request carried, including a tool a system MCP `enabled_tools`
allowlist leaves out, and its `info` line says policy keeps it off. Otherwise
one that a user, project, local or named profile file turns off is on,
including a tool a Codex `enabled_tools` allowlist leaves out, a server a
`mcp__<server>__*` rule denies, and a Claude Code server turned off with `/mcp`
in the project, which `.claude.json` records. A named profile file counts only
for a server the files a default user reads declare, and a T3 instance reads
the project files where its requests ran, as its CLI does.
While it was off no request carried it, so its cost is scaled from the
requests that did carry it to every request its line made in the window,
while its verdict and cost per use come from the uses recorded while it was
sent; its evidence says how many requests carried it. An MCP server's total is
its own part, scaled on the requests that carried the server, plus each of its
tools' totals, scaled on their own. One that no request in the window carried
gets an `unknown` line costing unknown, never zero. Claude Code's auto memory is
scaled the same way, from the main-agent requests that carried it. When it is
on but no recorded request carried it, as for a user who turned it off before
the window, its cost is unknown on any run, not zero.

The report is read-only: it offers nothing and writes nothing, even on a
terminal, and each change still names the edit a default user would make.
Exit codes are those of a run without a terminal, so a script can still tell
whether a default user would have anything to change. With `--ssh`, each
destination reads its own files the same way.

## MCP servers and instruction budgets

MCP servers include separate tool-schema and discovery-context costs. Those
details are part of the server total. Codex tool recommendations use
`mcp_servers.<id>.disabled_tools` only when the declaring server id is unambiguous and native completions prove
the raw tool name in every owning profile;
`enabled_tools` is the corresponding allow list. The report explains Claude's
`ENABLE_TOOL_SEARCH` and per-server `alwaysLoad`, and Codex's `omit_tools_from`
surfaces. These exposure controls do not establish net savings: search turns,
returned definitions, cache changes and repeated loading are not completely
attributable. A small frequently used server can be cheaper to load upfront.
An MCP tool with no switch of its own, or whose server's off already covers
it, has no line: its server's line includes its cost, and `--details` lists it.
App controls require the actual app id, which these transcripts do not map to
the exposed app namespaces; the report names the supported controls without
inventing per-app costs or a settings patch.

Each instruction file Claude Code or Codex loads gets a line with what it cost
over the window, its latest recorded length, and what an average 100 lines of
it cost per 30 days. Each request's cost of the file is shared evenly over its
own revision's lines, so a file edited during the window prices 100 lines at
every revision it sent, and a revision under 100 lines counts whole. Lines
differ in length, so this is about what shortening the file by 100 lines saves,
assuming the rest of the work is unchanged, not what removing particular lines
saves. A file now under 100 lines gives what the whole file cost instead, which
removing it saves. Neither figure exceeds what the file cost. What a line of
instructions is worth is not recorded, so the line gives no verdict and
`doctor` offers no change.

A CLAUDE.md of 200 recorded lines or more, past Claude Code's documented
guidance, gets a [`vibes`](#vibes) card. So does a Codex AGENTS.md at or above the selected
profiles' `project_doc_max_bytes` from the system and user configuration (32
KiB by default), where Codex may have cut it short: the recorded rendered bytes
include headers and wrappers, so only reaching the budget can mean truncation.
The card names the file that sets the budget, or says it is the default. A
project `.codex/config.toml` at a recorded directory or a named profile that
sets it gives no card, since the transcripts do not record which applied;
neither do profiles with different or unreadable budgets, or records with no
rendered text. Command-line overrides and original file sizes are unavailable.
Output-cap lines
still recommend no value because truncation-related read-back cannot be priced
from these transcripts.

An auto-compact window without enough evidence also shows how large that
model's requests got (median and 90th percentile), to judge whether a smaller
window would matter.

## How context is priced

Each piece is sized from the request shapes Claude Code records (tools, then the
system prompt, then messages) and converted to tokens with a characters-to-tokens
ratio measured from the same transcripts. It is priced at the cache position it
occupied in that request: cached read, 1h write, 5m write, then ordinary input.
Attachments have no recorded position, so one is priced only when every
position its history allows pays the same rate. Requests that could not be
priced are extrapolated from those that could, with a `~` and a 95% margin from
the priced requests' spread, and a piece with none is shown as unknown. An MCP
server's tools ride on its requests, so its total keeps its own margin rather
than adding its tools'.
Removing a piece can also shift later cache writes and compaction, which this
does not model. Claude requests without a recorded shape cannot price their
context pieces. Codex prices rendered chronological context with a quarter-token
per-character estimate; metadata-only pieces remain unknown. OpenCode's pieces
use the same estimate, each at the start of every request of its session.

Comparisons use the requests priced under both options and extrapolate to the
rest, assuming requests with missing usage resemble the measured ones, so a
verdict stands whenever any request was priced. The figure carries a `~` and its
margin of error, and `--details` says what share of requests was measured.

## What each line does

Every line says in one sentence what its setting or feature does, such as
"Lets Claude publish an HTML or Markdown file to claude.ai as an artifact: a
private, interactive page you can share" for the Artifact tool that
`enableArtifact` turns off. `--details` prints it under the line as `What:`,
and the walk opens each change with it. A section's question opens with what its
kind of feature is, such as what skills are, and each member's own sentence
shows when you split the section. The default report keeps each line to one
line.

Checked settings, built-in Claude Code tools, subagent types and the other
fixed lines use a sentence written for token-max. The tools' follow Claude
Code's [tools reference](https://code.claude.com/docs/en/tools-reference),
checked 2026-11-15. A skill or MCP tool uses the first sentence of the
description it ships, shortened to at most 200 characters: a skill's entry in
the skill listing its transcripts record, and a tool's own definition where a
transcript records one, as Claude Code's prompt and tool snapshots and Codex's
provided tools do. A Codex MCP namespace's description describes its server.
These descriptions are configuration, not conversation, so they are kept and
printed; skills synced from claude.ai share one line and one sentence. A
feature with neither says it has no recorded description, and an MCP server
without one names its tools instead.

## Without questions

`--no-interactive` makes `doctor` and `vibes` print as they do without a
terminal, even when stdin and stdout are one: no billing question, no walk or
checklist, no install question for an SSH destination, and no progress. A set
`CI`, other than `0` or `false`, and `TERM=dumb` do the same, since a CI job's
or an agent's pseudo-terminal has nobody to answer. Color still follows the
terminal and `NO_COLOR`. [`--billing`](#how-a-profile-pays) answers how each
Claude profile pays without a question. Progress that redraws more than its
own row, the panel, also needs stdin to be a terminal, so a run whose input is
piped, such as `< /dev/null`, shows at most the one progress line.

Three more `doctor` options narrow or extend the report for a script or an
agent, and print the report rather than walking through the changes, even on
a terminal, where they still ask how a profile pays unless `--billing`
answers:

- `--diff` ends the report with a `DIFF` section for each file, showing it as
  accepting every change listed would edit it, as the walk's confirm shows it:
  the changed lines with one line of context, and values that may hold a
  secret, such as an `env` variable no edit sets or an MCP server's headers,
  masked as `****`, as are an MCP server's launch arguments. It leaves out
  removing a never-used MCP server's configuration or adding it to
  `deniedMcpServers`, further questions the walk asks after a yes. An SSH
  destination makes its own diffs from its own files, masked there. Nothing is
  written. It conflicts with `--defaults`, whose settings files are pretended
  away.
- `--changes-only` leaves out EVERYTHING ELSE, every line that is no change.
- `--check NAME`, repeatable, prints only the lines whose name, section, such
  as never-used skills, or kind, such as Skills, contains `NAME`, ignoring
  case, and only the edits, steps and diffs of the changes on those lines. One
  that matches no line fails the run
  with exit `2`. The headline, total and comparison with the defaults still
  cover every line, and a dim line under them says what was left out. The exit
  code follows the lines shown, so `doctor --check "main-agent prompt cache"`
  exits `1` only when that setting should change. `--details`' evidence cards
  after the list still cover every check.

## Details and terminal layout

Use `--details` for each line's What sentence and evidence under it, the sources, then evidence
cards: every check's profiles, owner, baseline, assumptions, uncertainty, cost
components, break-evens, sensitivity scenarios, cache witnesses and sources,
and every piece of context, including MCP tools counted in their server's line
and pieces no longer sent. A piece of context several sources share is broken
down by the profiles that recorded its requests, with each one's requests and
cost. A background feature's evidence names three of the directories it ran in
and counts the rest. Repeated idle periods, cache witnesses and attempt estimates are
grouped by their recorded outcomes and reasons. Token ranges and combined costs
summarize modeled compactions; geometry sources are listed once. Identifiers in
grouped cache and attempt evidence are examples. No evidence is hidden behind
the walk's prompts or a top-N limit. The layout wraps long paths and
names on narrow terminals, where the name column narrows first and a line too
long for the width wraps under its name. A name or profile too long for its
column pushes the rest of its own line along rather than widening every line.
Redirected output keeps each line whole so paths and edits remain copyable.
Every line but the header is indented two cells. On terminals, the report's
colored dot carries each line's verdict, with a legend above the lines; a line
with a verdict keeps its name, value and figure bright, its saving green and
the rest dim, and a line without one is dim throughout. The headline counts
the changes in their verdict colors, notes on what was read are dim, and each
section heading has a rule after it. The walk colors its cards the same way:
the verdict in its color, the saving green, and labels dim. `NO_COLOR`
disables color, and `--plain` also disables decorative Unicode, and either
puts the verdict word back in place of the dot. Evidence cards keep their
verdict words and only add color, and each names its claim. Redirected output
is plain, and progress appears only on interactive stderr, never under
[`--no-interactive`](#without-questions).
Unicode decorations require a UTF-8 locale. Progress is one line that shows each
phase in turn and clears itself before the report. With Unicode on a stderr at
least 65 columns by 14 rows, and stdin a terminal too, it is instead a ten-row panel beside an animated
piggy bank: the phase, a bar of the bytes read or the checks done, the
sessions, requests and spend, and what the changes found so far save, with a
saving that depends on how usage is paid on a row of its own, written short,
such as `up to ~$200/mo ± $7.52 by billing`; the rest of this section
describes the line. While this host's
transcripts are read it is a bar of the bytes read out of the total discovery
found, with the time left to read them at the rate so far; the analysis after
reading has no measured fraction, so its phases show a spinner and how long
each has run, and checking settings also counts the checks done. Reading T3 Code's database, which follows the transcripts,
holds the line as the bar does, so under `--ssh` it shows over a later phase
until it ends.

Beside the bar and each phase after it, the line counts the requests,
sessions, tokens and API-price spend read so far: requests once across
profiles that share a history and across a response's streamed chunks, only
those in the window, and each subagent in the session that spawned it. The
spend appears once public prices load and sums the requests priced so far,
adding `plus requests with no known price` while any has none. Some figures only settle after reading, such as a
request record no response answers or a request T3 moves to another profile,
so the scan counts again once those are known, and once the analysis has
priced the scan the counts become the header's own. Each SSH host's totals
join them as its report arrives. The line `doctor` clears shows the header's
figures, or the total across hosts. Under `vibes --ssh` the destinations send
no usage, so the line counts this host alone and says so. On a narrow
terminal the line keeps the most useful figures that fit: while reading, the
spend, the requests, the time left to read, the sessions, the tokens, the
bytes read, then the savings of SSH hosts whose reports have arrived, which
stay last until the scan's step after reading, such as reading T3 Code's
database, ends.
A figure too wide for the room left is skipped, and narrower ones after it
still show.

While `doctor` checks settings, the line also counts the checks done, such as
`7/11 checks`, one per kind of check however long each runs, and tallies two
figures as each check lands: what the current
settings save against their harness defaults, as the report's
"Compared with defaults" line sums them, and what the changes found so far
save, as the total under the report's headline sums them. Each figure keeps
the report's kinds apart: a saving that depends on how usage is paid, such as
a pinned main-agent TTL, has its own "up to" figure, an estimate for a feature
that is off is counted beside the saving it joins, a change priced only in
part says so, and so does a setting or change whose amount wasn't measured.
An edit two lines make counts once, as the walk lists it. A figure whose
qualifier doesn't fit the row is dropped whole.
The tools, skills and MCP servers a settings file already turns off join the
defaults figure once the report is formatted, and the line then ends on the
report's own figures; each SSH host's figures join when its report arrives.
Under `--defaults` there is no comparison with the defaults, so the line
tallies only the changes. `vibes` counts its checks but tallies nothing, since
its advice is unmeasured. While checking, a narrow terminal keeps the count of
checks, the defaults figure, the changes found, the spend, the requests, the
"up to" figures, the sessions, the tokens, then a count of what wasn't
measured when nothing beside it was.

On a terminal, `doctor` and `vibes` open with token-max's name, say they are
about to scan this host's transcripts, and list each profile root found with
its transcript files and their size, then the SSH destinations added, or how to
add one with `--ssh`, before asking how a profile pays.

## Machine-readable output

The report is for people and has no machine-readable form; `--json` was
removed. Each machine output is its own sub-command with a named consumer, such
as the session export and the transcript audit below.

IDs in the report are opaque hashes. Shared histories are read once, and a
request whose profile is ambiguous counts once on the line its profiles share
(see [Profiles](#profiles)). Independent check savings must not be summed;
every total the report gives, such as the walk's running total or the
[savings against the defaults](#savings-against-the-defaults), says that
overlapping changes may save less.

## Session export

`token-max sessions` prints each session's usage at public API prices, one
JSON object per line, for tools that tie sessions to their own records, such
as kixel-ai/quest's `quest usage`. It takes `--since`, the profile and price
options, and `--ssh` as `doctor` does;
`token-max sessions --help` lists every field.

```sh
token-max sessions --since 2026-11-01
token-max sessions --repo ~/src/project --ssh devbox
token-max sessions --since 7d --harness codex --limit 20
token-max sessions --descendants --session 019a1b2c-3d4e-7f00-8a9b-0c1d2e3f4a5b --ssh devbox
```

`--harness` accepts `claude`, `codex`, `opencode` or `antigravity`, and repeats
to select several. Each host, this one and every `--ssh` destination, then
discovers and reads only the selected harnesses: the others' directories, T3
Code provider instances, OpenCode database and Antigravity transcripts are never
opened, so a missing or unreadable one cannot fail the run. Directory flags
still bound the scan, so `--claude-dir DIR --harness codex` reads nothing rather
than the default Codex home. Without `--harness` every harness is read.
`--repo DIR` selects sessions for the Git checkout containing `DIR`, with the
same [repository matching](#transcript-audit) as `audit`. If a session matches
through its checkout, the export still shows the recorded repository when it has
one. Omitting `--repo` leaves repository selection unrestricted.
`--limit N` keeps the newest N matching sessions across all hosts, measured by
their first request in the selected window. By default each host scans its selected history
and sends at most its newest N matching rows. The coordinator merges those rows,
keeps the newest N overall, and prints them oldest first.
`--session ID` repeats to select several sessions by their native ID, the
`session` field. By default only sessions whose ID matches exactly are printed,
each with the line an export without `--session` would print for it, and an ID
no session has prints nothing, as `--since` and `--repo` leave out what they
don't select. A Claude subagent's ID is its `agentId`, or its transcript's name
without `agent-` when its records name none. A session found on several hosts is
printed once for each, and `--harness` keeps only the selected harnesses'
sessions. Each `--ssh` destination is sent the
IDs and applies the same selection locally. An ID must be one a harness could
have written: letters, digits and `_.:/@<>+-`, up to 160 bytes; give one that
starts with `-` as `--session=ID`.

`--descendants` requires `--session`. It follows `parent` links through all
generations on the same host and harness, including Claude Code subagents,
Codex spawned threads and reviews, and OpenCode and Antigravity children.
Claude and Codex forks stay separate. Their copied requests still count only once.
Overlapping trees print each session once. With `--limit N`, the newest N
matching roots across hosts bring their whole trees, so more than N rows
can print. Each requested ID can count as a root, even inside another tree.
A limited export ranks only roots with a matching row in the window.
The usual time and repository filters still apply to each row.
A child can appear even when its immediate parent has no usage in the window.

A Claude subagent, and a Codex review or spawned thread, is a session of its
own that names the session it came from. Each session lists its native ID,
working directory, every Git branch its records name with the first and last
time, and its tokens and cost per model and reasoning effort. Branches come
from records in the `--since` window; when none names one, as in a Codex
session begun before it (Codex names its branch only when a session starts),
the last branch named before the window is listed. A request whose parts ran on
several models, such as an advisor call, counts once in each model's entry. A request copied
into another transcript, as a fork does, counts once, with its original
session. A cost is a lower bound, marked `"complete": false`, when a request
could not be priced or a transcript had unreadable or unfinished lines.

Each new row carries `"accounting": "incremental"`. Consumers can sum those
rows without collapsing sessions that start together. Older exports omit the
marker. When recorded, `forkedFrom` names the immediate Claude or Codex fork
source. Claude requests marked as copies count only where an original
occurrence exists. If the original disappears, the fork still reports only
its own work. See [session ownership](semantics.md#session-ownership).

A model's entry whose requests could not all be priced lists why in
`unpricedReasons`, each reason once, in the order first met; the field is
omitted when every request it reaches is priced, and an exporter older than it
omits it too. Adding the field is additive. The reasons are prose for people
and may be reworded between versions; for example, a missing count and a
missing rate are separate reasons (`cache reads unrecorded`,
`cache read rate unknown`) where older versions wrote one
(`cache reads/rate unknown`). Branch on `unpricedCodes` instead.

`unpricedCodes` gives the same entry's reasons as stable codes, each once, in
the order first met, for tools that branch on them instead of matching prose.
It is omitted exactly when `unpricedReasons` is, and an exporter older than it
omits it too; a consumer should read an absent field beside present
`unpricedReasons` as unknown. A catalog or pricing-rule gap, which a newer
catalog or token-max may price, is one of:

| Code | Meaning |
| --- | --- |
| `missing_catalog_rate` | The catalog lists no price for the model, or no rate for a charge it made |
| `unsupported_catalog_tiers` | The catalog's context tiers for the model are invalid or contradict the provider's documentation |
| `unsupported_service_tier` | The request's service tier is unrecorded, conflicting, or has no supported rate |
| `unsupported_speed` | The response speed has no verified rate |
| `unsupported_region` | The inference region has no supported rate |
| `unknown_write_billing_rules` | token-max has no cache-write billing rules for the model or API |
| `unsupported_server_tool` | A server tool ran whose fee token-max cannot price |
| `unknown_iteration_kind` | A usage iteration's kind is unknown, so its billing is |

`unsupported_service_tier` also covers a request whose transcript recorded no
tier where the rate depends on one: token-max cannot tell which rate applies,
and a later rule may settle it, so it counts as a pricing-rule gap rather than
missing usage. A request can name several codes when its gaps overlap, such
as a model missing from the catalog whose writes also lack their lifetime
split: repricing with a newer catalog clears only the first.

A transcript or usage gap, which repricing alone cannot recover, is one of:

| Code | Meaning |
| --- | --- |
| `unknown_model_provider` | The record names no model or provider to price it as |
| `missing_usage` | The record lacks token counts a charge needs |
| `missing_input_for_tier` | The record lacks the total input that picks a context tier |
| `unknown_cache_lifetime` | Cache writes are recorded without their split by lifetime, as when Claude Code zeroes both lifetimes under a nonzero total |
| `unverified_cumulative_delta` | Codex's cumulative usage gives no verified delta for the request |
| `missing_server_tool_coverage` | The record does not say which server tools ran |

A later token-max may add codes, so a consumer should treat an unknown one as
a gap of unknown kind. Unread lines never appear here: they stay in
`skippedLines` and `deferredBytes`, so a session can be incomplete with no
model listing a code.

`catalogRevision` is sixteen hex digits naming the price catalog and pricing
rules that priced the session: it changes when a `--prices-file` or the bundled
snapshot has different rates, when a `--prices-file` is read by a build whose
bundled snapshot lists other providers (which decide whether a Codex custom
provider is priced as OpenAI), or when a token-max build changes how it applies
them, even under the same version, and not when the same rates are read from
another path or at another time. Every `--ssh` destination prices with this
host's catalog and rules, so its sessions name the same revision. A consumer
that stored a session can reprice it when the revision differs. An exporter
older than it omits it. Adding either field is additive.
Compaction summaries the transcripts never recorded are not estimated here.

`skippedLines` counts a session's unreadable lines. `deferredBytes` counts the
bytes of unfinished trailing lines its transcripts' snapshot left out: a line
the writer had only half written when the scan froze the file. It comes from
the same snapshot as the session's totals, so it stays nonzero even if the
writer finishes the line before a consumer looks, and a consumer can tell that
the totals left it out; once the writer has finished the line, the next export
reads it and reports `0`. Sessions that share a transcript, as a fork and its
source do, each count its bytes. Both keep `complete` false while nonzero. An exporter older than
`deferredBytes` omits the field, so a consumer should read an absent field as
unknown, not `0`. Adding the field is additive.

With `--since`, only the transcripts the window depends on are read whole, so
a recent window costs what its own transcripts hold rather than the whole
history. Every transcript is first scanned for its record times and the
identifiers it shares with others: sessions, threads and their parents, fork
sources, requests and their API records, turns, and the record and tool keys
T3 links. A transcript is read whole when one of its records is timed in the
window, or is a request with no time, or when it shares an identifier with a
transcript read whole, such as an earlier copy of a streamed reply, a resumed
session's earlier branch and directory, or a subagent's parent. The lines
printed are the ones reading every transcript would print. Modification times
are not used, since a clock change or a copy can leave a transcript's earlier
than the records inside. A malformed record in a transcript left unread does not
fail the export. `doctor` reads every transcript, since its checks use the
history before the window too.

`--session` chooses the same way, starting instead from the Claude Code and
Codex transcripts that name one of the IDs, or, for a Claude subagent, are
named for it, and then reading whatever shares an identifier with those: its
parent's transcript, its subagents', a fork's source, a resumed session's
earlier transcript. A Claude subagent's records name its parent's session, so
selecting one subagent also reads the parent's other subagents. With `--since` too, only the selected sessions' transcripts
start the choice, so a wide window reads no unrelated session in it, and the
window then bounds which of their requests count. Identifiers are compared by
their 64-bit hashes, so another identifier sharing one can only make a
transcript read; the printed lines match IDs exactly. Antigravity reads only
the selected conversations' transcripts, and OpenCode its whole database, as
without `--session`.

What that first scan finds in each Claude Code and Codex transcript holds for
any `--since`, so `sessions`, `audit` and the scans on `--ssh` destinations keep
it in `token-max/window` under `$XDG_CACHE_HOME` or `~/.cache`, one file per
token-max build, and a later run, with the same window or another, rescans only
the transcripts that changed. The file holds, for each transcript, a digest of
its path, its file identity, length and modification and change times, its
latest record time, whether it has an untimed request, and 64-bit hashes of the
identifiers it shares; never a path, an identifier or a record's text. It is
readable only by you on Linux and macOS. A transcript is scanned again when its
identity, length, modification time or change time changed; Windows reports no
change time, so there a same-length rewrite that restores the modification time
goes unnoticed, as in the [scan cache](#repeat-runs). One written in the 2
seconds before the run began is scanned but not kept. The file is replaced
whole, so an interrupted or concurrent run leaves the old file or the new one,
and a damaged file is read as empty. A transcript no run has used for about a
week is dropped, and so is a build's file no run has written for a week; no
other file in the directory is touched.
Deleting the directory is always safe, and it changes only how long a run
takes, never what it prints.

Each line names its `host`: the `--ssh` destination as given, or null for this
host. Lines from every host are ordered together by first request; a session
whose history was copied between hosts is printed once per host, each with its
own `host`, and the consumer decides which to count.

Each line's `repositories` is resolved on the host that ran the session, so a
consumer never reads another host's path on its own. It is the repository
Codex recorded when the session started (`"repositoriesSource": "recorded"`),
or else the remote URLs of the Git checkout now containing `cwd`, a
subdirectory, linked worktree or symlinked directory included (`"checkout"`). A
checkout is read when the export runs and may have been replaced since the
session, so treat `checkout` as unverified. It is null when the directory no
longer exists or this user cannot read it (another user's, or a dropped network
mount), is in no checkout, or the checkout has no remote or an unreadable
config. URLs are read from the
repository's own config file, in the order it lists them, without following
includes or applying `insteadOf` rewrites, and are printed without userinfo,
query or fragment, so a credential such as `https://user:token@host` or
`https://host/r.git?access_token=t` never leaves the host; a URL whose
userinfo can't be told from its query, such as `https://host?x=a@b`, is left
out. A config
Git would reject fails the export, naming the file and line.

Every string prints with terminal controls and direction overrides escaped as
`\uXXXX`, which decodes to the same text, so a path, branch or URL, from this
host or a destination, cannot drive the terminal that shows the output.

Native session IDs never reach the report, which hashes them. Over SSH, they
cross only in a destination's session lines and audit findings.

## Transcript audit

`token-max audit` prints one JSON object of where a repository's Claude Code
and Codex sessions, T3 Code's included, spent tokens they need not have, priced
at public API prices, for the `token-audit` skill. Each finding points at its
transcript as `host`, `file` and 1-based `line`, so an agent reads only those
slices instead of whole transcripts. It prints no prompt, reply, tool input or
tool output text, only tool names, counts, times, prices, session metadata and
pointers. `token-max audit --help` lists every option.

```sh
token-max audit                  # the current directory's repository, last 14 days
token-max audit --all --since 2026-11-01
token-max audit --repo ~/src/other --ssh devbox --limit 20
```

It covers the sessions of the Git repository containing the current directory,
or the checkout `--repo` names, or every session with `--all`; outside a
checkout, it fails and says to pick one. A session matches when its current
checkout shares the selected Git directory (including linked worktrees), or
when a remote from the transcript or current checkout matches a selected
remote. Plain HTTPS, SSH, Git and scp-style remotes without whitespace compare
without scheme, user, port, `.git` or trailing slash, so
`git@host:o/r.git` matches `https://host/o/r`. An absolute scp-style path
keeps its leading slash in the key, so `git@host:/o/r.git` uses `host//o/r`.

The matcher uses the checkout's own
Git config, without following includes or applying `insteadOf` rewrites.
SSH destinations receive only the canonical plain remote keys. A repository
selection combined with `--ssh` requires at least one such remote.

A session whose directory is gone or in no
checkout, and that Codex recorded no remote for, is left out. Without `--since`
the window is the last 14 days, and the object names the window it used.

The object holds:

- `since`, `scope` (`all`, the plain `remotes`, or the `gitDir` when there
  are no plain remotes),
  `hosts` (null for this host, then each `--ssh` destination) and `limit`.
- `totals`: the sessions, requests and cost in scope, and the sessions whose
  cost is a lower bound (`incomplete`).
- `cacheMisses`: requests that lost cache reuse against the request before them
  in the session, as `total` and `byCause`, and the costliest as `hotspots`, each
  with its `cause`, the `change` for a control change, the tokens rewritten or
  sent again, the gap and the cache lifetime it was compared with, the tools
  the earlier request's response called, and pointers to both. Claude records
  those calls between the two requests; Codex records them before the earlier
  request's usage, so they can sit before the `previous` pointer. The causes are
  `tool_wait_ttl`, a tool call outlasting the cache; `idle_ttl`, a gap
  outlasting it with no tool call that did; `control_change`, a model, effort,
  speed, compaction or truncation `change`; and `prefix_bust`, reuse lost
  within the cache's lifetime with nothing else changed, which the transcript
  cannot explain: a changed prefix, such as an edited `CLAUDE.md` or a tool
  list that moved, or the provider evicting the cache early.
- `toolOutputs`: each tool's results (`byTool`), with their estimated tokens and
  what the requests that carried them paid for them, and the results carried
  the most (`hotspots`), each pointing at its call and its result.
- `sessions`: the sessions that stand out, each once in `list`, and one
  ranking per measure as indexes into it: `costliest`, `leastCached` (input not
  read from the cache), `mostInput` (input over every request), `largestStart`
  (the first prompt: always-loaded instructions, tools and memory), `subagents`
  (by cost), `mostToolCalls`, `mostToolErrors` and `longestStreaks` (the most
  calls in a row to one tool). Each session names its tool calls and errors,
  compactions, cache hit ratio and largest prompt, points `at` its first request,
  and lists the lines of its first requests in that file (`earlyLines`), to
  sample how it started, and of its first failed tool results (`errorLines`).
- `assumptions`: what the prices assume, which
  [the semantics](semantics.md#transcript-audit) explain, and for each host
  with OpenCode or Antigravity profiles in their default directories, or
  enabled OpenCode or Antigravity instances in a selected T3 state, that their
  sessions are not audited, since the audit reads only Claude Code and Codex
  transcripts. Directory flags select this host's profiles, so with them this
  host names only the T3 instances they select.

Every list is ranked and keeps `--limit` entries, 10 by default, so the object
fits an agent's context. A cost is a lower bound where `unpriced` counts
findings whose prices are unknown; a single finding's unknown cost is null,
never zero. A Codex session's tool errors are the commands, MCP calls and file
edits Codex recorded as failed, and null when it recorded none finishing. Each
counts once, for the thread its record names, even where another rollout, such
as its parent's, records it too.

Over `--ssh`, each destination audits its own sessions with this host's prices
and the repository's remotes this host sent, ranks them and sends only its
rankings, each no longer than the limit, and its tools' totals; this host adds
the tools across hosts, ranks every host's findings together and names each
pointer's host. Any failed host fails the whole run. Errors go to
stderr as JSON. Exit 0: printed. Exit 2: scan, pricing, argument or
cancellation failure.

### Reading a finding's lines

`token-max audit slice` prints the lines a finding points at, without their
text, for the skill to read:

```sh
token-max audit slice 'FILE' --lines '120-140,300-310'
token-max audit slice 'FILE' --lines 120-140 --ssh devbox
```

It prints each selected line once, in file order, as `{"line": N, "record":
...}`, at most 1000 lines per command; a range that runs past the end stops
there, and one that starts past it fails. The record keeps a line's structure
by where its fields sit in Claude Code's and Codex's records: types, times,
models, effort, tool names, statuses, exit codes and numbers. From a tool
call's input it keeps file paths, and each command's program, a known tool's
subcommand such as `git commit`, and flags without their values, read only up
to the command's first quote, escape, substitution, grouping, heredoc or
comment, since `sh` and PowerShell delimit what follows differently. A shell
given only a command string, as in `bash -lc 'make test'`, shows that script's
shape; any other call to a shell, Windows' `cmd`, `powershell` and `pwsh`
included, shows as `[shell, "?"]`, since each shell reads its
arguments its own way and any of them can be a script. Every other string
becomes its length, every key that could be data, such as a tool result's or
an MCP server's, or one at a record's own level that isn't a field slice keeps,
its length and position, and a line that is not JSON, such as one
torn mid-write, `{"unparsed": N}`, so later lines still read. Containers nested
past 100 levels show as their length, and a line over 256 MiB as
`{"oversized": N}`, its bytes; lines not asked for are never held.

`FILE` must be a Claude Code or Codex transcript that discovery finds in a
selected profile's history, as the audit read it: it is resolved, following
every link and `..`, before the check, so neither a path nor a link planted in a
history directory reads any other file, and the file opened must be the one
discovery found. A transcript in a project directory that links outside its
history directory is refused for the same reason, though `audit` reads it; the
skill hands such a finding to the person instead. The directory flags select profiles as `audit`'s do. With
`--ssh`, the destination checks the file against its own discovery and sends
the lines redacted, so no raw line leaves it, and this host checks each is
one it asked for and redacts it again, which leaves a redacted record as it
is, so what a destination sends shows no more than a transcript line would. Errors go to stderr as JSON. Exit 0: printed. Exit 2:
argument, read or SSH failure.

## Token audit skill

The `token-audit` skill has an agent run `token-max audit`, read the transcript
lines it points at, and report what wasted tokens, ranked by dollars: cache
busts, bloated or repeated tool calls, always-loaded context the sessions never
needed, and context they kept rediscovering. It offers each fix that edits a
file, such as an `AGENTS.md` line, and applies it only after a yes. Settings are
left to `doctor`.

```sh
token-max skill install          # this host's Claude Code home and ~/.agents
npx skills add kixel-ai/token-max --skill token-audit -g
```

Then ask for `/token-audit` in Claude Code, `$token-audit` in Codex, or a
transcript audit in OpenCode, Antigravity or any harness that reads Agent
Skills. Whichever harness runs it, the audit reads Claude Code's and Codex's
transcripts.

The installed `SKILL.md` checks for `token-max audit slice`, then runs
`token-max skill audit` to load the instructions from the binary. When
`token-max` is not on `PATH`, or is a release without
`token-max audit slice`, the skill runs it through `npx @kixel/crabx` from the home
directory, giving `token-max audit` the checkout with `--repo` unless it
audits the whole host, since npx in a checkout resolves packages through that
checkout's `node_modules` and `.npmrc`. Claude Code asks before each such
command: the skill pre-approves only an installed `token-max skill audit` and
`token-max audit`, with or without arguments, `token-max audit slice` included.
The capability check uses `token-max audit slice --help`, available since
0.1.1. If neither invocation works, the skill reports the failure and points
to the installation page. `token-max skill install` replaces any earlier
release's `SKILL.md` without `--force`. `vibes` counts 0.1.0's as missing,
since it pre-approved the npx fallback.

The agent reads every transcript line with
[`token-max audit slice`](#reading-a-findings-lines), on this host or, for a
pointer with a `host`, with `--ssh`, so prompts, replies, tool input and tool
output never reach its context, and needs no `jq` or shell recipe. A finding
that needs the raw text, or a file `audit slice` refuses, is left to the
person, with its file and line.

`token-max skill install` writes `token-audit/SKILL.md` into the `skills`
directory of Claude Code's home (`CLAUDE_CONFIG_DIR` or `~/.claude`) when it
exists, and of `~/.agents` when it, a Codex home (`CODEX_HOME` or `~/.codex`),
or OpenCode's or Antigravity's default directory exists. OpenCode and
Antigravity read user skills from `~/.agents/skills` too. Codex reads user skills from `~/.agents/skills` whatever its home, and
still reads its deprecated `$CODEX_HOME/skills`, so a copy there too would list
the skill twice. `--claude-dir` names the Claude Code homes instead and installs
nowhere else. `--project` writes the current directory's `.agents`, and
its `.claude` when that exists. A directory two of them reach through a
symlink is written once. A `SKILL.md` that already matches is left alone; one
that differs, such as an edited copy, stops the install before anything is
written, unless `--force` replaces it; an earlier release's copy holds no
edits and is replaced without it. A `SKILL.md` that is a link and
differs stops it even with `--force`, which never writes through a link, and
under `--project` so does one that links outside the current directory. Exit 0: printed or installed. Exit 2:
argument, read or write failure.

`token-max vibes` has a `Token audit skill` card for each host,
Kixel's pick, since what the audit saves is not measured. It looks for
`skills/token-audit/SKILL.md`, through any link, in each Claude Code
home, for Codex in `~/.agents` or its home, for OpenCode in `~/.agents` or
`~/.claude`, and for Antigravity where its inventory resolves the user skill
for each Gemini directory that selected it (`~/.gemini` or a T3 instance's
`--gemini-dir`): that home's `config`
and plugins and the root, else `~/.agents`, since Antigravity loads its own
copy first. Every home must load a current copy. Only `doctor` and `vibes`
look, since Antigravity's lookup reads its settings, which `sessions` and
`audit` never open. An Antigravity config that doesn't parse leaves its
install unknown, with no line on the card. An earlier stub, which pre-approves the `npx` fallback a checkout can
redirect or needs `jq`, counts as missing; nothing else of a copy is read. A copy in a
project's `.claude` or `.agents` serves only that project and doesn't count. A
disabled T3 instance is left out. When every profile finds the skill, the card
is quiet, so `doctor` doesn't offer `vibes` for it. Otherwise it names the
profiles missing it and, as a step by hand, `token-max skill install` with
`--claude-dir` for each Claude Code home missing it, and for each directory
whose earlier release's copy Antigravity loads in a `skills/token-audit`
directory, quoted when its path needs it. Such a copy that is a link is named
for removal first, since the install never writes through a link. One a
manifest names elsewhere is to be replaced where it is, or the manifest
changed, since others may read it. When Codex, OpenCode or Antigravity
needs the shared copy, the card names `--claude-dir ~/.agents` and asks to
create that directory if absent. This leaves an edited Claude Code copy alone.
When the shell's Claude Code home also needs the skill, a bare install covers
both. When no home needs naming, the card also offers `npx skills add`. A host with only OpenCode or
Antigravity gets the card too: the audit reads only Claude Code's and Codex's
transcripts, but the skill there can audit them on another host with `--ssh`.
With `--ssh`, each host looks in its own homes and the step runs there. Every
step also names `npx @kixel/crabx token-max` for a host where token-max isn't
on the `PATH`, such as an `--ssh` destination holding only the cached copy
`--ssh` put there. `doctor`
has no line for it, and it sets no exit code.

## Cache TTL

A profile's TTL resolves to one value only when every request in it, across all
of its recorded projects, gets that value from the same owner. The projects are
those its own requests ran in, once T3 has attributed them, so a project only a T3
instance used never unsettles native Claude Code's TTL. Where a project's own
settings file sets it, or a project defaults differently, the TTL line stays
unresolved for the profile, since no one edit to the user file covers every
project, and so do the checks that apply one TTL across the profile: the Bash
cap, keepalive pings, compaction windows and T3's idle modes. Native idle
compaction resolves each directory's TTL instead. A project directory that no
longer exists runs nothing more and decides nothing. An unset main TTL
whose billing is unknown stays pinnable while every project leaves it to the same
setting.

`ENABLE_PROMPT_CACHING_1H` sets 1h for the main agent and subagents alike, below
each bucket's own `promptCacheTtl` or `subagentPromptCacheTtl`. A line it owns
keeps naming it, and its change sets the bucket's own key instead, which
outranks the variable for that bucket alone; the line says so. Set in the
profile's own settings file, the key goes in that file. Set elsewhere, such
as in managed settings or the shell, the variable may reach profiles that each
read their own settings, so setting the key in each is a step by hand.

Unlinked API attempts stay in coverage. A TTL comparison may estimate input from
matching adjacent measured requests, including growing-context retry geometry
within one five-minute cache lifetime, with their IDs and assumptions reported;
original usage and historical billing stay unknown. Unsupported inputs leave their
own parts unpriced. Sensitivity scenarios accompany the aggregate
winner, and unknown fixed charges can cancel without pretending they cost zero.

OpenCode sends the Anthropic provider's `settings.cache.ttl` as given on every
cache marker of its requests to Anthropic, main agent, subagents and summaries
alike, so its line covers all of them at once and is named "Anthropic prompt
cache TTL". Unset, OpenCode sends no lifetime and Anthropic keeps its 5m
default. A value an Anthropic model sets for itself under
`providers.anthropic.models`, a value other than `5m` or `1h`, which Anthropic
rejects, a project file that changes the lifetime an Anthropic session there
ran with or the file that sets it, `warming` left on where an Anthropic session
ran, whose unrecorded pings keep caches warm on a schedule timed from
`cache.ttl`, or a latest session that ran OpenCode older than 2.2.0, which added
the setting, leaves the line advisory. A project file that cannot be read where
an Anthropic session ran may do either, so it does too. Except where a machine-managed
OpenCode config overrides it, `OPENCODE_CONFIG_CONTENT`, which OpenCode reads after
every other user or project file, outranks them: the lifetime and warming it sets
are the ones every session runs with, and its lifetime is changed there.
Requests to any other provider, including OpenCode's own
gateways, are not replayed: their cache lifetimes and write prices are not
documented the same way.

Cache replay preserves known, estimated and unknown predecessor states, including
unsupported attempts before the selected window. Missing cohort metadata spans
compatible histories; `--details` groups
their states and reasons. A comparison
stays unpriced when those histories imply different cache charges, while invariant
charges can still be compared.

Claude TTL checks also record each assistant reply's `promptCacheRequested` value
when present and compare it with the observed cache-write lifetime. When the
current setting is known and selected Main or Subagent traffic differs from it,
the check replays that mismatched traffic at its recorded or requested lifetime
in both scenarios. If that mismatch-fixed replay reverses the all-traffic winner,
ties, or has no priced winner, the line is advisory and `doctor` does not offer a
settings edit. `--defaults` skips this guard because its simulated values do not
describe the settings that produced the transcript. `--details` labels both
counterfactual ranges and reports the mismatched request and part counts.

## Compaction window

Compaction-window comparisons run after the TTL changes `doctor` recommends, as
keepalive and idle comparisons do, so an advisory TTL is not applied; they use
the current window as their baseline. Claude controls resolve environment overrides,
managed and user settings, including `modelSettings.<model>.autoCompactWindow`;
Codex uses `model_auto_compact_token_limit`. An unset Claude window uses each
model's latest observed automatic-compaction trigger under matching settings,
client, and version. Otherwise it uses Claude Code's documented default where
the version, model and rollout establish one. Native-1M models compact near
967K before Claude Code 2.1.334. The staged 400K default window compacts near
367K. Scheduled or self-hosted sessions, resumed long conversations, and a
large fixed prefix can use a larger window. Unrecognized IDs without a context
declaration use the client's 200K assumption before 2.1.323 and its 1M
assumption from that release. A bare unknown `claude-` ID honors a context
declaration from 2.1.324. A window larger than the model's context window replays
at that context window, as Claude Code caps it. Unresolved defaults, disabled
compaction, unsupported versions/scopes, and ambiguous named Codex profiles stay
advisory. A window that is set still gets its line when no selected request
exists, such as under a `--since` that excludes every one: the value and its
setting, with no verdict and no edit, since nothing replays it. Earlier
requests still gate it on the version, as a replayed line is, so `vibes`'
window cap card waits on the same upgrade; a profile with no recorded request
at all has no version to wait on, except an Antigravity profile, whose newest
run log still names one. Antigravity's override keeps its line even as a
percentage or a value with no token count. An unset window, or Claude's
`"auto"`, gets none. With no request to name a model, Claude gets one
line per setting in force: the top-level `autoCompactWindow` and each
`modelSettings` row that names a window, or the single override above them,
such as `CLAUDE_CODE_AUTO_COMPACT_WINDOW`, whose evidence names the settings it
outranks. Under `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` each line still shows the
window and its evidence says the trigger falls below it; with no model to
resolve that trigger against, `vibes` gives no cap for it.

`CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` resolves into the replayed trigger from every
environment the window reads, a T3 instance's included. An explicit window
below a context Claude Code establishes for the model compacts at that
percentage of it. A recorded project whose override differs from the home's
leaves the comparison unpriced, since its sessions compact elsewhere. Elsewhere, as under
an unset or capped window, the trigger rests on Claude Code's undocumented
default percentage, so the latest automatic compaction on the model counts
only from a session that started after every file setting the override, a
window or the context size last changed. A setting in the shell, which keeps no
such time, or no such compaction leaves the model's line advisory. A value of
100 or more never lowers a trigger; one that is not a number, or is below the
documented minimum of 1, leaves every line that reads it advisory.

A window change under the override is advisory, never offered: a window setting
is not the trigger there, so the line says to remove
`CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` first and run `doctor` again.

Candidates come from current controls, price-tier boundaries, provider limits,
and measured resumed-prefix geometry. For a setting that covers only models with
untiered prices, the replay also tries up to three evenly spaced windows across
the range of recorded input sizes above the resumed-prefix candidates and below
the current threshold. Added compactions use observed summary and resumed-prefix
sizes in matching cohorts; unsupported affected candidates stay unpriced. Observed compactions remain
charged once, including when earlier hypothetical passes might replace them.
Summary generation and cold resumed prefixes are included in net savings. Larger
observed summaries/prefixes, cold-summary costs, and the extra re-read spend that
would erase a saving accompany the aggregate winner. Lost detail and changed work
remain unmeasured risks, not zero-cost observations. Requests priced at an
assumed service tier decide only as
[Tier-sensitive verdicts](#tier-sensitive-verdicts) describes.

An [Antigravity](#antigravity) profile's window is `AGY_CLI_AUTO_COMPACT_OVERRIDE`,
read from the shell that runs token-max for `~/.gemini/antigravity-cli`, and
unset for any other root, or, for a T3 instance, from
the instance's `environment` entry, else the shell. `agy changelog`
(1.5.15, checked
2026-11-29) documents a token count, `K` and `M` suffixes, and a percentage of
the model's context window, which resolves against the price catalog's context
window for the model, so a model the catalog gives none leaves the line
advisory. Unset, agy compacts at a default its server sends, which no record
shows, so the line stays advisory and names no default; so does a secret T3
entry or a value agy doesn't document. Before 1.5.15 the variable applied only
to some models, so the line also stays advisory when the newest log runs an
older agy, with an upgrade line. The change is a step by hand: export the value in
the shell that starts agy, or set the T3 instance's entry, since token-max edits
neither a shell profile nor T3's settings. Gemini's implicit cache guarantees
no lifetime, so each candidate is priced twice, once with the current
window keeping every uncertain cache hit and the candidate losing it, and once
the reverse, and only a saving both agree
on counts; see [Replay semantics](semantics.md#antigravity).

The line weighs cost alone. A smaller window for output quality is a
[`vibes`](#auto-compact-window-cap) card beside it, which never changes the
line's verdict.

## Turn-end compaction

Codex's `model_post_turn_compact_threshold_percent` compacts a conversation
after a turn's final response once its context reaches that percentage of the
usable context window or the auto-compact limit; unset or zero is off, and the
limit still applies before each request ([config reference](https://developers.openai.com/codex/config-reference),
[Codex's source](https://github.com/openai/codex/blob/rust-v0.171.0/codex-rs/core/src/session/context_window.rs),
checked 2026-11-23). The line replays candidate thresholds against the current
one, under the limit the [compaction window](#compaction-window) line
recommends, and recommends the cheapest. Its baseline names the threshold and
the limit it replayed. `doctor` offers the two edits apart, so when the limit
is one the window line recommends, the threshold's card says its saving assumes
that limit is set too. Both replay in one pass, so a turn's end that compacts
first spares the limit's compaction before the next request.

A turn ends where the transcript records its completion, so an interrupted turn
compacts nothing. Its context is its final request's input and output, and the
usable window is the one Codex last recorded for the model, which is the model's
context window less the share Codex reserves. A model with no recorded window
leaves its turns unpriced.

Candidates are the current threshold and, as percentages of each model's usable
window, its price-tier boundaries and the auto-compact limit. This is not a
search over every percentage. Any threshold but off compacts a turn that ends
at the limit, so thresholds above the limit's percentage replay alike and the
highest wins their tie. With no limit set, Codex's built-in one is not
recorded. The compactions it caused stay charged as recorded, and a turn the
session carried on from without one ended under it. A session's final turn
under its threshold is decided only when it ended with no more context than
some request the model carried into a next request on the same model; otherwise the threshold is unpriced
there. A threshold already in force replays only lower
ones: a higher one, or off, would need the detail its recorded summaries
dropped.

A summary at a turn's end reads the conversation while its cache is warm: what
the turn's final request read from the cache is read again, and the rest is
ordinary input. Its output and the prefix the next request resumes from use the
same calibration as the window replay. It replaces only the context the turn
finished with, so what the next turn adds stays, and a next request on another
model leaves the threshold unpriced. That next request starts cold, later ones
reuse the prefix, and a session's final turn pays for its summary and gets
nothing back. Every recorded compaction stays charged once, and a turn that one
follows adds none. Larger summaries, a summary that reads nothing from the
cache, and the re-read spend that would erase a saving accompany the winner.

A threshold no recorded turn reached decides nothing, unless some turn's end
could not be decided, such as one on a model with no recorded usable window,
which might compact under one threshold and not another. A tie with the current
threshold, or a candidate that could not be priced beside none that wins, is not
enough evidence. Neither is any threshold beside an auto-compact limit the
replay cannot model, such as one scoped to the body after the prefix. A named profile, a `profiles` table or a project's
`.codex/config.toml` that sets the threshold keeps the line advisory, since
which applied is not recorded, as does a latest recorded Codex before v0.156.0,
which added the setting. A threshold that is set, zero included, still gets its
line with no verdict when no selected request exists. Lost detail and changed
work remain unmeasured risks.

Native Codex transcripts record no billed service tier, so their requests are
priced at an assumed one and, as for the compaction window, the line gives a
verdict only when no tier could reverse it (see
[Tier-sensitive verdicts](#tier-sensitive-verdicts)); otherwise `--details`
shows each threshold's priced saving, and the line gives no verdict.

## Idle compaction

Idle compaction compares on and off over the same window, first with current
controls and then after applicable TTL and window changes. The latter aggregate
estimate decides: positive on-minus-off cost favors off, negative favors on, and
a zero tie, such as when no gap was long enough to trigger, is not enough evidence. Final periods incur expected summary cost
without an invented return benefit. A sensitivity crossing zero does not veto the
point estimate. A recommended 5m main TTL or a window at/below the idle threshold
makes idle compaction inapplicable.

The native toggle defaults to true, requires Claude Code v2.1.290+, enabled
auto-compaction and a 1h main TTL; versions before v2.1.314 also need confirmed
feature availability. The threshold defaults to 200,000 tokens, with a 100,000
floor for `CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS`. This check does not tune it.
Current user, project/local, managed and active-profile environment owners are
read separately from historical metadata. Missing directories, unknown execution
mode/version/flags or unresolved controls leave the sessions they affect
unpriced. On and off are paired session by session, and a session that cannot be
priced both ways is extrapolated from the priced sessions where idle compaction
could act, marked with `~` and a 95% margin; a session it could not act on
counts exactly, even when its replay failed. With no such session priced, the line is not enough evidence. Native CLI interactivity needs REPL provenance; Desktop
labels alone do not establish local/SSH execution. T3's proactive policies are
outside this native check.

Only verified native informational notices attribute an applied idle summary.
`precomputed` alone does not. Where comparable known-on outcomes exist, their
same-version/client/flag applied fraction estimates unobserved activation,
including final periods. Otherwise the deciding assumption leaves the client
open and awake for one documented near-expiry trigger. Closed/open alternatives,
summary-size and timing sensitivity, the activation break-even and extra re-read
cost per resumed summary accompany the recommendation. Missing boundaries never
prove that discarded or unlogged summaries did not run. Without linked billed
summary output and full resumed-prefix calibration, affected hypothetical costs
stay unknown; `postTokens` alone cannot establish the full request.

## T3 Code

T3's Claude Code, Codex and OpenCode instances reuse their native histories,
including retained histories of disabled instances. An OpenCode instance owns
the sessions its threads name and the subagent sessions they spawned; the rest
of the database stays native OpenCode's. An OpenCode instance with a
`serverUrl` runs on a server whose history token-max does not read, so its
spend is an explicit coverage gap. An OpenCode instance reads
`OPENCODE_CONFIG_CONTENT` from its own environment, never this shell's, and
names that entry in T3's settings where the lifetime it sets is changed; a
secret value leaves its cache TTL unknown. Only an enabled instance the settings
name counts toward the missing history homes. An Antigravity instance owns every
conversation in the private directory T3 gives it. Shared homes, Codex shadow-home
symlinks and request identities are deduplicated. T3 Usage aggregates are never
added to native billed requests. Unsupported providers are explicit coverage
gaps. Each T3 state gets a line naming the model its
`textGenerationModelSelection` resolves to for titles, branch names, PR text and
other generated text, with the narrower selections that replace it; their cost
is unmeasured because T3 runs them in ephemeral sessions. Native terminal
suggestions, recaps, goal check-ins and keepalive guidance do not control them.

The report names T3's `providerInstances.<id>.config.autoCompactWindow` when
it overrides a native Claude window. Thread speed selection belongs to
`modelSelection.options.fastMode` or `.serviceTier`, with Codex's native fallback
when omitted. Current browser/new-thread selections are unavailable and remain
advisory. A uniquely joined historical requested tier never fills a billed tier.
Disabled instances and unresolved environment, launch or machine-policy overrides
keep historical cost but receive advisory current guidance.

An instance that reads a native home's settings shares that file's lines with
native Claude Code or Codex, such as the cache TTL, the Bash cap, auto memory
and every tool, skill and MCP server (see [Profiles](#profiles)). The settings
T3 itself decides, such as thread fast mode and effort and an instance's
window override, are the instance's own lines. Instances whose idle compaction
inherits the global `idleCompaction` share one idle line naming T3's
`settings.json`. A request T3 could not settle leaves open only the
controls its possible owners read on different lines; lines that act for one
owner alone extrapolate over it instead (see [T3 evidence](t3.md#requests-t3-cannot-settle)).

Optional SQLite metadata uses the bundled SQLite library; no system SQLite
executable is needed. One read-only transaction supplies a consistent WAL view,
then closes before analysis. Queries return allowlisted native identities, run
state, token counts, timestamps, requested speed and lifecycle predicates only.
No message text, credentials or connection catalog is exported. Schema, size,
query-budget and read-only WAL failures leave native usage intact with an
explicit metadata gap. The native file and database snapshot bounds are reported
separately; later or ambiguous evidence cannot supply a historical join.

`t3-idle-compaction` compares `off`, `onReturn` and `beforeCacheExpires`
under current and recommended TTL/window controls using the shared cache,
compaction calibration and API pricing. Each mode's cost is what it changes
from the recorded history, so charges every mode shares cancel. The proactive
timer starts two minutes before the observed cache expiry, for eligible
completed main threads with at least 200,000 tokens. Five-minute and one-hour
caches both apply. In-memory timers disappear on server restart, so generation
remains conditional on server liveness. `onReturn` assumes the SDK offers a
resume dialog when a new run resumes a cold session of at least 200,000 tokens
and the user accepts it; the adapter does not infer an unrecorded acceptance.
It needs no T3 lifecycle guard. `off` also suppresses that dialog. Summaries
pay warm or cold input plus output; later requests pay their full changed
prefixes, and final proactive summaries have no invented return benefit.
The lifecycle guards for each gap are rebuilt from T3's event log at every
completed-run event and when the timer would fire. T3 keeps about one day of
that log, so the check's window starts where the log is complete, and gaps
that open earlier stay as recorded in every mode. Unknown lifecycle or missing
compatible full-prefix calibration leaves that session unpriced; each mode is
paired with the current one session by session and extrapolated over such
sessions, as the native check does. A mode no session prices, or an unresolved
window, leaves the line unpriced, and the report names the first missing input. See [T3 evidence and sources](t3.md) for supported schema
and limits.

## Other hosts over SSH

`--ssh HOST` (repeatable) audits a machine you reach with OpenSSH, using your
SSH configuration, keys and known hosts without prompting, along with this
host, which every run audits. Each destination runs this build of token-max,
which token-max puts there itself, or fetches there with
[crabx](https://crabx.kixel.me) as below. Linux and macOS destinations on x86_64
or arm64 are supported.
`token-max sessions` takes the same flags, and each destination sends only its
priced session lines; `token-max audit` too, and each destination sends only
its ranked findings. `token-max vibes` takes them too, and each destination
sends only its cards and, for a walk, the changes they offer.

```sh
token-max doctor --ssh devbox --ssh user@laptop
```

The destination discovers that host's own profiles from its home and
environment and reads its transcripts and settings, priced from the one catalog
this host loads and sends it. For a report it runs `token-max doctor --ssh-scan`,
which runs every check there and sends back only its finished report. For
session lines it runs `token-max sessions --ssh-scan`, which sends back only
the priced session lines of that host's transcripts. For an audit it runs
`token-max audit --ssh-scan`, which sends back only its ranked findings. Either way its transcripts
and scan never leave it, and this host never holds more than its own scan.
A destination may not be trustworthy, so this host reads at most 16 MiB of
its report, its `vibes` advice or a walk's preview, 64 MiB of its audit
findings, 256 MiB of its session lines, 1 MiB of its profiles or of the files it wrote, and 1 KiB of its
header. Each value's lists and maps are also charged the inline size of
every entry they decode into, against the same limit, so many tiny entries
can't decode into far more than was sent; memory stays within a small
multiple of the limit, not exactly under it. A destination that sends more fails the run, naming
the limit it passed. For scale, a report from a host with ten gigabytes of transcripts is
about 170 KB, and all of that host's session lines about 12 MB.
When a destination reports an error, this host names the destination and the
command you invoked. The message comes from a failure category, with a generic
message for an unknown category. A slice failure the destination reports about
the requested file includes that path if it is at most 1 KiB, escaped for
output and intact when decoded from JSON, and identifies the file with line
zero. Errors omit paths known only to the destination.

Destinations connect while this host's profiles are asked about. For a report,
each first sends the roots of the Claude profiles it asks about, waits for the
answers [How a profile pays](#how-a-profile-pays) describes, and scans once
they arrive, while later hosts are asked. A destination that fails while
earlier questions are asked stops the run before the next question.

Each run first asks the destination its OS and architecture, over the
connection that then runs the audit:

- **On this host's platform**, it prefers a copy of this exact binary. Without
  one cached there, token-max sends itself over SSH and the destination checks
  its SHA-256, caches it, and then checks that it runs, so this needs no
  internet there. A copy that does not run, for example because the destination
  has an older glibc or mounts its cache `noexec`, stays cached and is not sent
  again; each run checks that it runs there, so a cache shared with another system, or a glibc upgrade, uses it
  where it runs, and otherwise the next step applies.
- **Where no copy runs, or on another platform**, a binary there runs only when
  it is this build, which `token-max --ssh-build` tells by a fingerprint of the
  analyzer: every source file, the manifest and `Cargo.lock`, the same for a
  crates.io build and a checkout of one commit, and not the version, which every
  build after a release shares. It asks each installed `token-max` on the
  non-interactive `PATH` (absolute entries only; an empty or relative one names
  the directory the login shell started in), in `$CRABX_INSTALL_DIR` if set in
  that shell (taken as set, even relative), in `$XDG_BIN_HOME`, `$XDG_DATA_HOME/../bin` and `~/.local/bin`
  (where crabx's installers and 0.0.1's put it), and in `$CARGO_HOME/bin`
  (default `~/.cargo/bin`), and runs the first that matches. A `token-max` that
  is the same file as a `crabx` the search finds is crabx's launcher, which runs the
  release it saved without requiring an attestation, so it is not run; the
  `crabx` step below covers it. One that answers
  another fingerprint or none, such as a release before `--ssh-build`, is
  skipped. With no match, the destination runs `crabx token-max@<version>`
  from the same directories, or else `npx -y @kixel/crabx token-max@<version>`,
  each with `--require-attestation`, and runs what it fetched if it is this
  build. Pinning the version makes crabx skip its 24-hour wait on unpinned
  releases, and requiring the attestation makes it refuse a release without a
  verified GitHub Artifact Attestation, rather than only one whose attestation
  fails. token-max never downloads anything on its own. crabx itself runs only on glibc
  2.28 or later and does not retry with a build that fails to start, so for an
  older or musl Linux destination, run a statically linked
  (musl) build of token-max here, which copies there and runs, or install this
  build there with `cargo install`.
- **With neither `crabx` nor `npx` there**, on a terminal `doctor` and `vibes`
  ask whether to install crabx on that destination, naming the command,
  `curl --proto =https --tlsv1.2 -fsSL https://crabx.kixel.me/install.sh | sh`,
  which installs only crabx into that user's `~/.local/bin` (or
  `$CRABX_INSTALL_DIR`), and carry on after a yes. After a no, at the end of
  input (which also skips every later question), off a terminal, and for
  `sessions` and `audit`, the run fails and
  names the `curl` command, `cargo install crabx`, and the command that installs
  this build there: `cargo install --locked --git ... --rev <commit>`, pinned to
  the commit this build was made from. A build cannot know whether that commit
  was pushed, so the error also says to copy a checkout of it there and run
  `cargo install --locked --path .` from its root. A build from a modified tree,
  or without git, has no commit to name and says so. The error also names each
  binary it skipped and the build each reported.

Every SSH connection gives up on a destination that does not answer within 30
seconds, or that stops answering keepalives for a minute.

Copies are cached in `~/.cache/token-max/ssh` there (or under `$XDG_CACHE_HOME`
when that is an absolute path; a relative one is ignored, as the XDG
specification says), named by their digest and readable by their user only.
Later runs refresh their last-used time. Each new upload removes
digest-named copies and partial uploads older than 30 whole days, so it needs
`find` there, and a prune that fails fails the run. Older coordinators do not
refresh timestamps, so they may need to upload their copies again after
pruning. An audit already underway finishes even if its cache entry is pruned.

`--claude-dir`, `--codex-dir`, `--opencode-dir`, `--antigravity-dir` and `--t3-dir` select this host's profiles only.

Each host is analyzed on its own, and a run of several hosts prints one
report whose rows span them: a row's tag names its host, as `[this host]`,
`[devbox]` or, where a host read several profiles, `[devbox:~/.claude/settings.json]`,
and a section's row sums its members on every host, each listed under
`--details` with its own tag. Under `--details`, or when a host has a note
such as a profile it could not read, each host's notes and evidence follow
the rows, under a title naming the host. The report opens with one
total: the hosts' requests, the input and output tokens they recorded (cache reads and writes included) and their sessions, their spend at API prices, and the sum of what the
changes they offer save every 30 days and of what their settings save against
the defaults, with each saving's percent of the hosts'
spend together. Offered changes may overlap, within a host or between hosts, so
applying them all can save less than that sum, as the total says. The hosts' figures are added as they are, so a history copied between
hosts counts on each, and the total counts it twice; token-max does not
compare request IDs across hosts. A figure marked `~` on any host keeps its `~`
in the total, and the hosts' margins of error combine in quadrature, which
assumes each host's history is an independent sample; where histories are
copied between hosts the errors are correlated, so the total's margin can be
too small. Any failed
host, connection or stream before the reports are printed fails the whole run
with exit 2 and no report, and Ctrl-C then stops every destination. After
the reports, a failure during the walk, a Ctrl-C during its questions, or a
Ctrl-C after the yes that leaves a host unwritten also exits 2. On a terminal,
`doctor` walks through every host's changes and writes each on its own host, as
[On SSH hosts](#on-ssh-hosts) describes. Every percent is of the hosts' spend
together.

## Keepalive pings

The `keepalive` check asks whether pinging an idle session just under its cache
lifetime would cost less than the cache misses it avoids. It compares leaving
sessions idle, Claude idle compaction where that check recommends it, and
pinging for each cap on how long to keep going. Claude uses the main TTL `doctor`
recommends changing to, else the current one, else the one the latest main-agent
request wrote; an advisory TTL is not applied. Codex uses the documented 30-minute lifetime of models that bill cache
writes. Each cap replays the entire session with the same recommended compaction
window as the idle alternative, carrying ping context and cache warmth forward. A ping is the median recorded request, and a session that never came
back pings for the whole cap, since transcripts do not record when a client
closed. The details show every cap, the same caps if those sessions closed at
once, and how soon they would need to close for pinging to pay.

Neither harness has a capped keepalive setting: a `/loop` task pings on a fixed
schedule until cancelled or for seven days, and Codex cannot schedule pings. A
priced result is therefore advisory and never changes the exit code; one priced
at an assumed service tier is reported only as
[Tier-sensitive verdicts](#tier-sensitive-verdicts) describes. Current
ping state stays unknown: recorded turns, including scheduled-task turns, are
activity, and their metadata does not establish whether they are keepalive pings.

## Fast mode

The `fast-mode` check names the current effective local preference, its owner
and the standard-speed replacement: Claude `fastMode: false`, or Codex
`service_tier = "default"`. When the current setting's premium over the
recorded usage is above zero, turning it off is worth considering (yellow, exit
0), and `doctor` offers it when the profile's own file owns the setting: the
premium is measured, but the speed it buys is not valued. A premium measured at
nothing keeps the setting, and one that can't be priced, such as with no
recorded usage, gives no verdict. Use `/fast off` for an active session.
Standard current settings never receive a change because of historical premium
sessions.

Claude resolution includes `fastModePerSessionOptIn`, managed `fastMode: false`,
project/local files at recorded working directories, model support and the active
profile's `CLAUDE_CODE_DISABLE_FAST_MODE`. Codex resolves local system/user
settings, independent fast/ultrafast feature gates and local requirements.
Unresolved named/legacy profile selection, project trust/overrides,
unsupported providers and unsupported models stay advisory. Unrecorded CLI/session overrides
and remote account policy are unknown, not inferred from old sessions.

Each card separates observed response-speed premiums from a current-setting
estimate applied to recorded usage. Native Codex usage records do not record a
billed tier; requested turn/thread settings are retained separately and never
count as a billed premium. Claude response usage can record billed speed. Missing
speed, usage or exact pricing stays unknown. Dollar comparisons use the same
model and standard API rates, preserving recorded cache reads, write lifetimes,
geography and context tiers. These are **rate-only API-price equivalents**:
Claude's separate fast/standard caches mean cache-switch effects are excluded.
They hold work constant, do not value latency, and make no combined savings
claim. A plan counts fast mode its own way; see
[Plans and API prices](#plans-and-api-prices). Fast mode compares with the current
profile, independently of the TTL/window/idle recommendations.

Measured Codex usage without a billed tier receives a **conditional API equivalent**
in the shared pricing layer. It uses a supported historical requested tier, or
standard rates when the request omits a tier or says `auto`. Omitted and `auto`
can inherit a nonstandard OpenAI project default; requests can also be served at
a different tier. Today's config never establishes a historical tier. Unsupported
requested tiers, conflicting evidence, missing usage and unavailable prices stay
unknown. Recorded effective tiers always take precedence.

Reports count conditional requests separately from recorded tier coverage.
`--details` shows standard, fast and ultrafast served-tier scenarios for
conditionally priced parts, preserving recorded tiers and all context/cache
categories. Unsupported scenarios, including Flex and Scale without verified
rates, remain unknown. These are sensitivity examples, not bounds on actual
charges. Context keep/off winners that depend on missing tiers stay advisory because
tier sensitivity could reverse them; compaction and keepalive winners follow
[Tier-sensitive verdicts](#tier-sensitive-verdicts). SSH reports use the same pricing and evidence.

### Tier-sensitive verdicts

The compaction window, turn-end compaction and keepalive lines reach a verdict
on requests priced at an assumed tier only when no tier could reverse it. A
service tier multiplies all of a request's token rates by one positive factor,
so scaling a saving never flips its sign. Each session's saving at an assumed
tier, and the saving at recorded tiers pooled, must go the same way as the
verdict. A session's charges are split wherever one tier would scale them
differently: a model whose premium rate differs, such as 2x against 2.5x, a
summary priced at its sample's requested tier rather than the session's, or a
side of a context threshold whose premium rate is unpublished. Each part must
go the verdict's way: every one saves for a change, or none saves for keeping the current
setting. One that went the other way could be scaled past the rest by a dearer
or cheaper tier, so the line gives no verdict. The rule assumes one tier bills
every request of a session, in history and in the replay; a tier changed within
a session, such as by `/fast` or a server serving another tier, could break it.
The line's dollars stay priced at the assumed tier, and it says so. A change
verdict always adds summaries or pings, which cost, so it settles only when
each session's saving outweighs them. For a window or threshold, the rule
settles the winner against the current setting; a tier could still make another
candidate cheaper than the winner.
Flex and Scale have no verified rate, so charges pool by their documented
default, fast and ultrafast rates, and no bound over the multipliers is shown.

## Background generation

The `background-generation` check prints one line per feature: Claude prompt
suggestions, session recaps, goal check-ins and subagent progress summaries, and
Codex automatic recaps. Each names its current value and the setting that turns
it off: `promptSuggestionEnabled`, `awaySummaryEnabled`,
`CLAUDE_CODE_GOAL_CHECKIN_MINUTES=0`,
`CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES=1` or `tui.auto_recap = false`.

Separate lines retain distinct owners across recorded projects and charge only
their requests. Claude project/local settings and their `env` blocks participate;
Codex uses trusted project config layers, closest to the working directory first.
Missing directories, unknown trust and unrecorded profile selection stay advisory.
When two lines of one feature would read the same, each tag names its group inside
the brackets: why it resolved apart (`working directory changed`, `working directory
missing`, `working directory absent`, `launch environment conflict`, or for Codex
`legacy profile configuration`, `named config profiles`, `named profiles change root
or trust` or `project trust unknown`),
then how many directories, then one of them. A line that already differs carries none.
Current files are applied to history as an estimate, not proof of past settings.

Neither client logs these requests, so suggestion and recap costs are estimated
at each recorded interactive-terminal turn where they would have run. Their uses
are not recorded either, so one never counts as unused: a whole cost above
`--max-cost-per-use` is worth considering off, an advisory, and one below it is
kept. Goal check-ins and Codex recaps
cannot be told apart in transcripts, so their cost is shown as unknown.

Claude Code records no subagent progress summary either, so that line's cost is
unknown wherever a subagent ran, and nothing, kept, where none did. Claude Code
2.1.318 is the first to honor its switch; when the switch is set on an older
install, the line counts summaries as on and names the upgrade as the only
step. `doctor` never offers the switch, since no cost backs it.

## Vibes

`token-max vibes` is the advice the transcripts can't price, which `doctor`
leaves out so that every line of its report is measured. It reads the hosts,
profiles and window `doctor` reads, takes the same selection and output flags (`--since`,
the directory flags, `--ssh`, `--plain`, `--no-interactive`, `--billing` and
`--prices-file`), and asks the same question about [how a profile pays](#how-a-profile-pays).

Each piece of advice is a card: the setting or feature, the change advised
when it names one, what the setting does, the advice beside what was measured,
and `Source`, which says whose advice it is, a provider's page or
Kixel's pick. A card has no verdict and no saving, and nothing here sets
an exit code.

| Card | When |
| --- | --- |
| [Bash timeout cap](#bash-timeout-cap) | Every Claude settings file: the cap beside the long waits measured under it. |
| [Transcript retention](#transcript-retention) | A Claude profile whose `cleanupPeriodDays` is under 365, the default of 30 included: the disk its transcripts take, and the change to 365. |
| [Auto-compact window](#auto-compact-window-cap) | Every compaction window line: Kixel's cap of 400K for Claude and Antigravity and 240K for Codex, beside `doctor`'s replay of it. |
| [Main-session default](#main-session-default) | Every resolved Claude Code and Codex main-session default: Kixel's pick of a model and effort beside what each recorded pair cost, and past `high` the provider's guidance. |
| [Subagent default](#subagent-default) | A profile that sets `CLAUDE_CODE_SUBAGENT_EFFORT` or Codex's `agents.default_subagent_reasoning_effort`: past `high` the provider's guidance and the change to `high`, and an upgrade when the latest Claude Code ignores the variable. |
| An instruction file | A CLAUDE.md or CLAUDE.local.md of 200 lines or more, past Claude Code's [guidance](https://code.claude.com/docs/en/memory#write-effective-instructions), or an AGENTS.md at or above the byte budget Codex [loads](https://learn.chatgpt.com/docs/agent-configuration/agents-md), with what each 100 lines of it costs. An [Antigravity rule file](#antigravity-rule-file-size) past the 24,000 bytes Google documents. |
| Explore subagent | Claude's built-in Explore ran off Haiku: what it cost, the same tokens on the cheapest model, the model guide's tip, and the agent file that follows it as a step by hand. |
| Fable weekly use | Any Fable request in the window: what they cost, and Anthropic's [plan rule](https://support.claude.com/en/articles/15424964-claude-fable-models-on-your-plan). |
| [Advisor model](#advisor-model) | Every Claude settings file: with no `advisorModel`, the advisor one rank above the main-session default, citing Claude Code's [advisor page](https://code.claude.com/docs/en/advisor). |
| [Auto memory](#auto-memory-in-vibes) | Every auto memory or Codex memories line: off is advised when most main sessions ran in a repository with a CLAUDE.md or AGENTS.md. |
| [Code intelligence](#code-intelligence) | Claude sessions read or edited files of a typed language whose official language server plugin a new session wouldn't load: Anthropic's [costs page](https://code.claude.com/docs/en/costs#install-code-intelligence-plugins-for-typed-languages). |
| OpenCode upgrade | An OpenCode profile whose latest session, by the creation time OpenCode recorded, was created by a version before 2.3.2 and sent a request to GPT-6.2 or later (such as `gpt-6.2-sol`, `gpt-6.2-astra` or `gpt-6.3-astra`), which never cache a Responses request's top-level instructions but do cache a leading developer message ([prompt caching guide](https://developers.openai.com/api/docs/guides/prompt-caching), [openai/codex#62312](https://github.com/openai/codex/issues/62312)); a [user's report](https://x.com/TekonBurns/status/2123525121168314876) says 2.3.2 moved OpenCode's system prompt there. A resumed older session is not the latest, since a session records the version that created it. It names the version alone, as for Codex, prices nothing, and a version that isn't plain digits gets no card. |
| [Token audit skill](#token-audit-skill) | Every Claude Code, Codex, OpenCode and Antigravity profile: the `token-audit` skill's install step for the profiles whose harness doesn't find it, and quiet when all do. |

The effort, instruction-file, subagent, Fable and advisor lines stay in `doctor`, where
their costs are measured; only the advice about them is here.

On a terminal, the cards are a [checklist](#the-checklist), each unchecked:
Space checks a card that names the settings to change, Enter shows the checked
edits as a diff of each file and `y` writes them. With `--plain`, or on a
terminal too small for the checklist, such a card ends with `Change`, the edit and its file, and asks
`Accept?` with `y`, `n` or `q` to stop, and the accepted edits are shown as a
diff and written after a final yes. Every other card is shown with no question.
Either way the write uses the checks, lock and [backups](#backups) `doctor`
uses. One card is one edit to one file, even
when it sets two keys. A change another owner would override, such as a shell
variable or T3, is named on its card as a step by hand. Without a terminal,
`vibes` prints the cards, each change naming its edit, and edits nothing.

`doctor` offers `vibes` when its walk ends, counting the cards that advise
something, as `vibes`' own heading does: a setting already as advised still
has its card in `vibes`, and is not worth the question. A card whose setting a
change `doctor` just wrote moves, such as the
[compaction window](#auto-compact-window-cap), reads as it does after that
change, and the count is taken after the writes. Under `--defaults`,
`doctor` doesn't mention `vibes`, since its count would be of settings
pretended away and `vibes` reads the settings as they are. With `--ssh`, each host's cards name their host, and
each destination checks and writes its own files, as in
[`doctor`'s walk](#on-ssh-hosts).

### Bash timeout cap

Claude Code waits on a foreground Bash call for at most
`max(BASH_MAX_TIMEOUT_MS, BASH_DEFAULT_TIMEOUT_MS)`, 600000 ms by default,
then moves the command to the background. A wait at least as long as the cache
TTL lets the cache expire before the model replies, so the next request
rewrites the whole prefix.

The card compares the cap with the main-agent TTL in effect now: the current
setting, else the lifetime the latest main-agent request wrote. It never uses
a TTL `doctor` recommends changing to. The card `doctor` hands off to comes
from the scan made before `doctor` wrote anything, so once its walk writes a
main-agent TTL change for the profile, the card offers no edit and asks for
`token-max vibes` again, which compares the cap with the new TTL. It advises 240000 ms
under a 5m cache and 3300000 ms under 1h, a margin that leaves room for the
model's reply on either side of the wait, whenever the cap is anything else: a
higher cap comes down, and a lower one goes up. That margin is Kixel's pick, not a measurement, and the card
says so. A cap already there, or one with no TTL to compare with or an owner
T3 left unsettled, has a card that advises nothing.

The card counts the foreground Bash waits that outlasted the cache the
starting request wrote, how many hit their timeout or slept in a polling loop,
and what their cache misses cost at API prices over the window: the prefix the next request
wrote instead of read, at the write rate minus the read rate. Those are
measured. A wait of 5m or more whose request recorded no cache lifetime, under a TTL the
card can't resolve, is counted as not compared rather than as short; a shorter
one fits under either lifetime. What another cap would save is not: a lower cap doesn't kill a
command, which keeps running in the background, where checking on it takes
later turns the transcripts can't predict; a higher cap trades those check-ins
for longer foreground waits. Some commands need longer in the foreground, so
the card is advice to weigh: `doctor` gives it no line or verdict, and offers
it only through `vibes` once its own walk ends. When the owner of the cap
can't be resolved, the card says the cap it read may not be the one the
sessions ran under. Project and local settings,
which override the user file the edit goes to, are not read, and the card
says so.

Background commands and the user's own processes are unaffected by the cap.
Codex's `background_terminal_max_timeout` bounds one poll of a background
terminal, and each poll reads the cache, so it has no card.

### Transcript retention

Claude Code deletes a transcript, with its subagent transcripts and spilled tool
results, once it is older than `cleanupPeriodDays`, 30 days unless set. token-max
replays those transcripts, so a shorter period leaves it less history to measure
and to compare, and a deleted transcript is gone: the setting stops only future
deletion. Claude Desktop and Cowork transcripts are exempt from the sweep by
default, so the period is not a limit on every transcript. When a profile's value is under 365, the card advises 365 and says how
much disk the transcripts the scan read take today, from their sizes. A year is
Kixel's pick: a longer period grows disk without bound for a heavy
user, and 90 days loses longer comparisons. The card names whose file sets the
value; the edit goes in the user's settings file, and a managed file's value,
which outranks it, is a step by hand. Project and local settings are not read, and a
T3 instance whose launch arguments may replace the settings file has no card.
A period of a year or more, or a value Claude Code rejects (not a whole number of
days of at least 1), has no card.

Codex has no card: its [configuration reference](https://developers.openai.com/codex/config-reference)
lists no setting that deletes old `sessions/`.

### Auto-compact window cap

Every [compaction window](#compaction-window) line gets a card capping the
window at 400K tokens for Claude Code and Antigravity and 240K for Codex. The
cap is for output quality, not cost, and it is Kixel's pick. For Claude the card also
cites Anthropic's [context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows)
page, which says accuracy and recall degrade as a context grows. No OpenAI page
says how Codex's output changes with the window, and Google's
[long-context guide](https://aistudio.google.com/docs/long-context) (checked
2026-11-30) speaks only of retrieving several facts at once, so those cards rest
on Kixel's pick alone and say so. Gemini 4's 1M window matches Claude's
native-1M models, hence the same cap.

The card advises the cap when the window is above it, including an unset
window on a native-1M Claude model that still compacts near 967K. When the
400K Claude default applies, its 367K trigger already satisfies the cap and
the card offers no edit. A smaller window, such as a 200K model's, also gets
a card that advises nothing, and
so does one token-max can't resolve, such as an unset Codex limit or an unset
`AGY_CLI_AUTO_COMPACT_OVERRIDE`, whose default Google's server sends and no
record shows: setting the cap there could raise a smaller default.

The card names the line's verdict, which weighs cost alone, and stays apart
from it. Where the window is above the cap, the line's replay prices the cap
beside its own candidates but never recommends it: the verdict stays the best
of the windows the evidence names, and `--details` lists the cap's replay
after them. When the evidence names the cap's window itself, such as a
measured resumed prefix of exactly 240K, it is an ordinary candidate. The card gives what the cap saves or costs every 30 days
against the current window, both at the cache TTL the line replays, or says
what the cap costs is not measured, and why: the replay could not price it,
or priced it at an assumed service tier.

The cap goes through the same edit the line's own change makes: where the
owner holds it, as a model's `modelSettings` row. A change the line would leave
by hand is left by hand here too, and so is a window the line can't rely on its
owner to set, such as a Codex limit under named profiles, a `body_after_prefix`
scope, or any window under `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`, whose step waits
on removing the override. Antigravity's cap is always a
step by hand, exporting the variable or setting a T3 instance's entry, after
any agy upgrade the line names.

When `doctor`'s walk writes the line's change, the card reads as it does after
it. A recommended window at or under the cap leaves nothing to advise, and one
above it is the window the card caps. A written change on another window line
of the same harness leaves edits the scan can't check, so the card advises
nothing and asks for a fresh `token-max vibes`. A change declined, or never confirmed, leaves the card as
the scan read it.

### Antigravity rule file size

Google's [rules page](https://antigravity.google/docs/rules) (checked
2026-11-30) says Antigravity truncates any rule file past 24,000 bytes, counted
after its `@[label](path)` includes expand, and `agy changelog` says the end was
cut off silently on every turn. Each [rule file](#antigravity)
larger than that on disk gets a card naming its size and how far past the
limit it is; it never quotes the file. token-max doesn't expand includes, so
the card says the end is cut off unless the includes expand to less than they
take on disk, and a file under the limit whose includes take it over gets no
card. What the
cut-off rules cost or would have changed is not measured, so the card has no
change to offer.

Skills get no card: Google publishes no size limit for a `SKILL.md`, though
`agy plugin validate` warns past 24 KB.

### Main-session default

Kixel's pick of a main-session default is Claude Opus 5.6
(`claude-opus-5-6`) at `medium` for Claude Code and Sol 6.2 (`gpt-6.2-sol`)
at `high` for Codex; Opus 5.6 at `high` and Sol 6.2 at `xhigh` are fine
defaults too (`PICKS` in `src/effort.rs`); Kixel picks no Antigravity
default. Each resolved Claude Code and Codex
[`Main-session effort`](#main-session-effort) line gets a card comparing the
model and the level it runs at with the pick. Any other default, a different
model or a different level, is advised to move to the pick, and one
Kixel accepts has a card that advises nothing. The card shows what each
recorded model and effort pair cost, as the line does; a different model or
effort changes the output tokens, so what the pick would cost is not measured.
Past `high`, it also quotes the provider's guidance: for Claude, `xhigh` and
`max` cite Anthropic's
[model guide](https://claude.dev/blog/which-claude-model-should-you-build-with/)
(past `high`, test the next model up at a lower effort), and `max` also the
[model configuration docs](https://code.claude.com/docs/en/model-config#choose-an-effort-level)
(`max` is prone to overthinking; test it before adopting it broadly). For
Codex, `xhigh` and `max` cite OpenAI's
[reasoning guide](https://developers.openai.com/api/docs/guides/reasoning)
(`xhigh` only where evals show a benefit; `max` for the most complex tasks,
evaluated against `xhigh`). A default Kixel accepts gets no caution,
so Sol 6.2 at `xhigh` is not warned against. An unresolved default, such as a
T3 thread's or one a managed policy token-max can't read may lock (see
[Replay semantics](semantics.md)), has no card.

The change writes the settings that decide the default, model and effort
together in one edit to the profile's own settings file: Claude's `model` (or
the `ANTHROPIC_MODEL` that file's `env` sets) and the level setting the pick's
model resolves to, such as `modelSettings.claude-opus-5-6.effortLevel` or
`env.CLAUDE_CODE_EFFORT_LEVEL`; Codex's `model` and `model_reasoning_effort`,
each under `[models.new_thread]` when set there, otherwise at the top level.
These are saved defaults for new local threads. Per-run overrides go unseen.
`doctor --details` also shows the file setting `plan_mode_reasoning_effort`
for each configured profile. The card leaves that separate Plan-mode value alone.
The level is resolved for the pick's model, since Claude keeps a level per
model. Moving from Opus 5.5 to Opus 5.6 with a level saved only for 5.5
changes just the model, since Opus 5.6 defaults to `medium`. When no setting names the model,
the edit sets it in the profile's file, and a `[1m]` the current model names
carries over to the pick. When another file or a shell variable decides
either setting, a managed `lockedEffortLevel` owns the level, or a
`maxEffortLevel` below the pick's level would lower it,
the whole change is a step by hand naming each setting; so is a new model on
a cloud provider, such as Bedrock, which spells model IDs its own way, whether
the profile's or the project's settings turn it on. The Windows registry is
not read, so a `lockedEffortLevel` set there goes unseen and the card still
offers its edit. A Codex level with no model set or recorded has no card.

Switching to Opus 5.6 requires Claude Code 2.1.354 or later. If an install
that reads the model setting is older, the card puts the
[harness upgrade](#harness-upgrades) before the manual settings change. For a
pinned client or an unknown version, it asks you to check the version first.

A Claude pick that the [`availableModels` allowlist](#model-allowlist) blocks,
for any profile on the card or any other whose model the edit would change,
such as one that reads the edited file as its project's, is not offered: the card names the setting that excludes it and advises
nothing. When token-max can't tell whether the list permits the pick, the
change is still offered and the card says why it can't tell.

### Subagent default

A profile that sets a default subagent effort, Claude Code's
`CLAUDE_CODE_SUBAGENT_EFFORT` or Codex's
`agents.default_subagent_reasoning_effort`, gets a card naming the level and
the model it pairs with: `CLAUDE_CODE_SUBAGENT_MODEL` or
`agents.default_subagent_model` when set, else the main session's model. It
applies when neither the Agent call nor the agent's definition names an
effort. Unset, subagents follow the main session, which the
[`Main-session default`](#main-session-default) card covers, so there is no
card.

Past `high`, the card quotes the same provider guidance as the main-session
card and offers Kixel's pick, `high`, which every model that takes
effort accepts. The edit sets the variable where it is set now: `env` in the
profile's Claude `settings.json` or the key in its Codex `config.toml`. A
shell variable, a T3 instance's own `environment` entry, or another file that
sets it makes the change a step by hand naming that setting.
An agent file's `effort:` or an Agent call's effort overrides the default and
is left alone; the [subagent lines](#subagent-models) show it. At or below
`high` the card advises nothing.

Claude Code reads `CLAUDE_CODE_SUBAGENT_EFFORT` from 2.1.316
([changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md)).
A profile with no recorded session gets no version caution.
When an install on the profile's settings last ran an older Claude Code, the
card says the variable is ignored and, under the [harness upgrade](#harness-upgrades) rules,
advises upgrading; past `high` it still offers the change to `high`, which
applies once Claude Code is upgraded. Profiles that
share the setting but pair it with different subagent models get a card each.
Only the profile's own settings and environment, or a T3 instance's, are
read; a project's settings that set the variable are not.

A T3 instance can set these variables as secret or sensitive entries, which
token-max never reads. A secret subagent model, `_MODEL_FORCE` or Explore cap
gets its own card that names the model as one token-max cannot resolve and
says which entry it couldn't read. A secret effort gives no card, and the
[subagent lines](#subagent-models) mark only the effort unresolved, keeping
their model attribution.

### Auto memory in vibes

Kixel's pick: a lasting fact about a project belongs in its
repository, where it is reviewed and every host and teammate sees it, not
saved silently on one machine by Claude Code's auto memory
(`autoMemoryEnabled`) or Codex memories (`features.memories`). So when memory
is on and more than half of a line's main sessions in the window ran in a
repository with a `CLAUDE.md`, `.claude/CLAUDE.md` or `AGENTS.md`, the card
advises turning it off, and says what share of sessions qualified.

A session counts at the directory of its latest main-agent request. It ran in
such a repository when its transcript recorded Claude Code loading one of those
files as the project's, from that directory or one above it, compared once
symlinks resolve while both directories exist; or when one sits
now between that directory and the root of the Git checkout that holds it,
outside the profile's own directory, where the user's file lives. Whether Git tracks
the file is not read. Codex records its AGENTS.md text without a path, so its
sessions are read from the directory alone. A session with neither, because
its directory is gone or unrecorded, counts as without one, and the card
names how many did.

A session counts for the line whose profile ran it. When a T3 instance shares
native Claude Code's history, a session T3 settled to the instance counts for
the instance's line, not the native one. A session whose owner T3 could not
settle counts when every candidate owner is on the line, such as native Claude
Code and an instance sharing its `settings.json`; otherwise, including when T3
names an owner outside the home, the card leaves it out and says how many it
left out. So does a session whose turns T3 matched to profiles on different
lines, so no session counts on two.

Where the advice doesn't hold, the card advises nothing: memory already off,
or too few sessions in a repository, where memory may be the only place a fact
is kept. It never repeats [`doctor`'s measured line](#reading-the-report),
which judges memory by its cost per use and stays as it is; the card quotes
that line's total cost and uses as evidence. When that line already
recommends or suggests memory off and `doctor`'s walk asks, the card advises
nothing; the walk doesn't ask about an edit saving under $1/mo, so then the
card offers it. Otherwise the card offers the same edit `doctor` would make,
including its steps by hand for a named Codex profile or an untrusted project
that may set memories too.

### Code intelligence

A [code intelligence plugin](https://code.claude.com/docs/en/plugins/code-intelligence)
runs a language server for Claude Code, so Claude looks up symbols instead of
searching text and sees the errors its edits introduce. Anthropic's
[costs page](https://code.claude.com/docs/en/costs#install-code-intelligence-plugins-for-typed-languages)
recommends one for typed languages; what it saves is not measured. Only the
page's statically typed languages get a card: its Lua, PHP, Python, Ruby and
Liquid plugins are left out, since that advice doesn't name them.

Each Claude settings file gets one card per such language whose files its
sessions read or edited (`Read`, `Edit`, `MultiEdit` or `Write`), by the
extensions each plugin's marketplace entry maps: the share of the window's
sessions that touched one, a subagent's counted as its parent's, and the
projects they ran in. A call whose result was an error, such as a read of a
file that doesn't exist, or that has no result, such as one interrupted,
counts for nothing. Only the language is kept, never the path. A project is
the main checkout of the Git repository holding the session's directory, past
any symbolic link, or for a directory removed since, such as a worktree, the
nearest one that remains. A repository at or above home, such as one of
dotfiles, holds no project. Marker files such as `Cargo.toml` are not read:
most recorded directories are gone by the time the report runs.

The card judges only what a new session gets now, from the profile's plugins
directory and its user and managed settings, read when the report is built:

- **Installed** when `installed_plugins.json` in the profile's plugins
  directory (`CLAUDE_CODE_PLUGIN_CACHE_DIR`, `~` read as home, else `plugins`
  in the profile) holds a user or managed record of
  `<plugin>@claude-plugins-official`. A project or local record installs it
  only for the project holding the directory it names, found as a session's
  is, so a record made from a worktree, a subdirectory or a linked path counts
  for its checkout; the card names the directory as recorded. Outside a Git
  checkout, a record counts only for its own directory, and for none once
  that directory is removed, as Claude Code matches it. Records for
  every project the sessions ran in, when each session recorded its directory,
  serve them as well as a user install.
- **On**, for a user or managed install, by the `enabledPlugins` entry that
  wins: managed settings, then the user's. A project or local install is
  turned on in that project's settings, which the card doesn't read. An entry
  may be `true`, `false` or a list of version constraints; only `true` turns
  the plugin on, as Claude Code loads it. With no entry, a plugin is on: its
  [`defaultEnabled`](https://code.claude.com/docs/en/plugins-reference#defaultenabled)
  defaults to `true`, and no official language server plugin sets it.

It doesn't replay which plugin each past session loaded, so a project's local
or project settings, another marketplace's copy of a plugin, plugins synced
from claude.ai or loaded with `--plugin-dir`, and managed marketplace policy
are not read. The advice is always for the official copy:

| State for a new session | Change |
| --- | --- |
| Not installed for every project | By hand: `claude plugin install <plugin>@claude-plugins-official`, since `enabledPlugins` turns a plugin on but doesn't download it. A bare install goes to whichever directories the shell selects, so the step sets `CLAUDE_CONFIG_DIR` to the profile, unsetting it only for the default `~/.claude` that the shell doesn't name, and sets or unsets `CLAUDE_CODE_PLUGIN_CACHE_DIR` as the profile has it. For a T3 instance whose launch arguments, secret environment values or machine policy can replace its settings, the card names the plugins directory it read, which the instance may not use, and the step names no directory. |
| Installed, and turned off in the user settings | `enabledPlugins` set to `true` there, offered as an edit. For a T3 instance whose launch arguments, secret environment values or machine policy can replace the settings it reads, the card says the user settings turn it off only if the instance reads them, and the step, by hand, names no file. |
| Turned off by managed settings | None. |
| Installed and on | None. |

The plugin doesn't include its language server, such as `rust-analyzer`, so
each card names it and each step starts by installing it on the `PATH` claude
starts with, as the plugin's README says. token-max doesn't check that `PATH`:
it can't know the one claude starts with, which settings' `env`, a T3
instance's environment, a login shell or rustup's proxies change. Claude Code
checks it from the real one, and `/plugin`'s **Errors** tab shows
`Executable not found in $PATH` for a server it can't find.

When `permissions.deny` in managed or user settings turns off the `LSP` tool,
which Claude looks symbols up with, the card says the plugin would give only
diagnostics after edits. So does a card whose settings file a `doctor` change
denying the `LSP` tool writes, once the walk has written it.

Profiles share a card only when they share a settings file and a plugins
directory, by its real path; cards that share only the settings file name their plugins
directory. A session whose recorded profiles span more than one card, such as
T3 history two homes could hold, is left out and counted apart; a language
only such sessions touched gets a quiet card saying so, when anything is
missing. History T3 left unsettled counts for the card holding all its
recorded profiles, as on every other line. A
disabled T3 instance gets no card. When `installed_plugins.json` or an
`enabledPlugins` entry holds what Claude Code would not write, or the registry
isn't a file, the card says so in place of its advice, and nothing else fails;
a T3 value for the plugins directory that token-max can't read, such as a
secret, or a relative `CLAUDE_CODE_PLUGIN_CACHE_DIR`, which claude reads from
wherever it starts, leaves a quiet card saying so. So does a cached admin-console
setting for the plugin directory, an official language server plugin, or a
rule denying `LSP`. Unrelated plugins and deny rules leave the advice alone.
The `sessions` export never reads
plugins. Claude Code's own recommendation dialog settings are not read.

## Main-session effort

Each settings file that decides it gets one `Main-session effort` line, and a
T3 instance its own: the reasoning effort its main
session defaults to, the level it runs at, what each recorded model and effort
pair cost over the window and how many requests it ran, and the setting that
changes the default. A different effort changes the output tokens, so no cost
is repriced, no saving is claimed, and the line gives no verdict; `doctor`
never offers to change it. A default token-max cannot resolve, such as a T3
thread's selection, is unknown.

Each resolved Claude Code and Codex default gets a
[`Main-session default`](#main-session-default) card in `vibes`, which
suggests Kixel's pick and quotes the provider's guidance past `high`; Kixel
picks no Antigravity default, so its line has no card. The Antigravity CLI's
line names `model` in its `settings.json`, whose label, such as
`Gemini 4 Neon (High)`, carries the effort, and is unknown when no model is
saved, since the plan's default is in no local file; a T3 instance's is
unknown, as T3 picks each thread's. See
[default effort](semantics.md#main-session-effort) for how the default
resolves.

## Subagent models

The report gives every Claude Code subagent
type (Explore, Plan, general-purpose, forks and each custom agent), every
Codex agent role, every OpenCode subagent and every Antigravity agent its own line: what it cost over
how many runs, the models and reasoning efforts it ran on, where its model came
from, and what the same recorded tokens would cost on the provider's cheapest
current model (the newest Haiku, the cheapest current GPT, the cheapest current
model on the OpenCode run's provider, or the cheapest
Gemini model Antigravity offers, Gemini 3.8 Flash). Like feature costs, these
are totals over the whole window. Each line names the settings that change the
model and the effort, such as `model:` and `effort:` in
`~/.claude/agents/Explore.md`, a Codex role file's `model` and `[agents]
default_subagent_model`, OpenCode's `agents.<name>.model` (and its variant, or
OpenCode 1's `agent.<name>.model` and `variant`), or an Antigravity agent file's `model:` tier; an
Antigravity built-in such as `pro` has no setting, and no Antigravity agent
file sets an effort. A file that replaces a built-in such as Explore must
restate its tool restriction and system prompt.

The lines are evidence, never recommendations: their dot is dim, with no
verdict, and they do not change the exit code or offer a change. A cheaper model trades
capability, and the main agent's extra work after a weaker subagent cannot be
attributed. The reprice assumes the same turns, and a lower effort's cost
cannot be measured. The source is unknown when today's settings and agent
files do not explain the recorded model, for example after a file changed.

When Claude's built-in Explore ran off Haiku, a [`vibes`](#vibes) card gives what it cost,
the same tokens on the cheapest model, and the tip from Anthropic's
[model guide](https://claude.dev/blog/which-claude-model-should-you-build-with/):
a user agent named `Explore` with `model: haiku`. Its `Change` asks for a new
file in the profile's `agents` directory as a step by hand, with no question
(Claude Code names an agent by its frontmatter, so any unused `.md` file name
works):
the file replaces the built-in's system prompt, which Anthropic doesn't
publish, so token-max can't write one that explores the same way. The step
restates what Claude Code's
[subagent docs](https://code.claude.com/docs/en/sub-agents#built-in-subagents)
do give: `disallowedTools: Write, Edit` and `omitClaudeMd: true`, since the
built-in starts without CLAUDE.md. It doesn't suggest
`CLAUDE_CODE_SUBAGENT_MODEL_FORCE`, which moves every subagent to the model,
not just Explore. Runs recorded as the built-in can predate an `Explore.md`
there now, the profile's or a project's: the step names only the `agents`
directories the other runs still need a file in, and once every run's directory
has one the card says so and advises nothing. A file counts only with the
`name` and `description` Claude Code requires. Where
`CLAUDE_CODE_SUBAGENT_MODEL_FORCE` applies, per profile and project, it drops
an agent file's model, so the card says the tip doesn't apply to those runs and
asks for no file there; where agent settings are unresolved, such as a T3
instance's unreadable subagent variable, whether a file's model would apply is unknown, and the
card says so and asks for no file there either. A run of an agent file
named `Explore`, which replaces the built-in, gets none. Other types get no card:
the guide splits subagents by whether they search or edit, which the
transcripts don't record.
See [subagent models](semantics.md#subagent-models).

## Fable weekly use

The report gives every Claude settings file whose profiles sign in to
Anthropic its own Fable line, shared by native Claude Code and the T3
instances that use it: what its Fable requests cost at API prices in each 7-day span
of the window, counted back from the report. With any Fable request, a
[`vibes`](#vibes) card gives their cost beside the plan rule Anthropic documents in
[Fable models on your plan](https://support.claude.com/en/articles/15424964-claude-fable-models-on-your-plan),
as [Plans and API prices](#plans-and-api-prices) describes: on a Claude Max or
Ultra plan or a Team or seat-based Enterprise premium seat, Fable models can
use up to half the weekly usage limit and use it faster than other models; on
Pro or a Team or seat-based Enterprise standard seat they run on usage credits;
on usage-based Enterprise they bill at API rates. Weeks before the profile's first Fable request
are left out.

No plan limit is published in tokens or dollars, so the line shows no share of
the limit and gives no verdict: its dot is dim, and it never changes the exit
code or offers a change. The figures are partial evidence, which the card
says too. The cap counts Fable
use on every Claude surface, such as claude.ai and Claude Desktop, while the
line covers only its profiles' recorded sessions, and it may include requests
paid with usage credits after the cap was reached. The plan's weekly reset time
is not recorded, so spans end at the report rather than at a reset. When
a Claude profile with another settings file that signs in to Anthropic reads
the same transcripts,
the line says how many Fable requests it shares, since whose they were is
unknown; one on a cloud provider has no plan limit and is not counted. A profile
with a true provider variable, one of those `--defaults` keeps, is billed
through its cloud provider and gets no line.
Change the model with `/model` or the `model` setting.
See [Fable weekly use](semantics.md#fable-weekly-use).

## Advisor model

Claude Code's [advisor](https://code.claude.com/docs/en/advisor) is a
second model Claude consults at decision points, which reads the whole
conversation at its own rates. Each Claude settings file gets a
[`vibes`](#vibes) card for it, ranked against the main-session default that
[effort](semantics.md#main-session-effort) resolves: the `model` setting or
`ANTHROPIC_MODEL`, else the latest recorded main-session model.

With no `advisorModel` set, the card suggests one rank above that default,
Kixel's pick: `opus` for a Haiku or Sonnet main, `fable` for an Opus
main, and none for a Fable main, which Claude Code pairs only with a Fable
advisor. It cites the page's claim that a faster main model with a stronger
advisor "typically costs less than running the stronger model throughout",
and offers to write `advisorModel` to the profile's settings file, saying
that a project whose own settings pick another main model takes it too, since
the edit pairs the advisor with every project's model. When no setting names
the main model, or `model` is null, the card ranks against the latest recorded
main-session model and says a session's `/model` or `--model` choice may run
another one. When a project's settings file sets the main model, in `model`
or `env.ANTHROPIC_MODEL`, the card offers no edit, since an advisor in the
profile's file would pair with every project's model. The card doesn't read
other recorded projects' settings for a model they set; its caveat covers
them. What the
pairing saves or costs is not measured. A main model Claude Code attaches no
advisor to (Sonnet or Opus before 4.6, Haiku before 4.5), or one token-max
can't resolve, gets a card that advises nothing.

The [Main-session default](#main-session-default) card comes first. When its
edit would move the main model, the advisor card says what accepting it would
change, such as a Fable advisor instead of Opus for a Sonnet user taking the
Opus default. On a terminal, a yes to that edit rebuilds the advisor card
against the accepted model before it is asked; a no leaves the card as built.
Any profile's default card whose edit writes the main model this card ranks
against rebuilds it, such as one writing a file this profile reads as its
project's, and the rebuilt card takes the written file as the model's owner:
a project's file then owning it leaves the suggestion by hand, even when the
profile runs that model already. When several
such cards' edits reach it, the one whose write wins comes first.

The card says no advisor would load, and offers no edit, when the settings or
environment read set `CLAUDE_CODE_DISABLE_ADVISOR_TOOL`, send requests to
Amazon Bedrock (or its Mantle endpoint), Google Cloud's Agent Platform or
Microsoft Foundry, or turn off the feature flag the advisor needs:
`DISABLE_TELEMETRY` or `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` with any
value, or a true `DO_NOT_TRACK`, `CLAUDE_CODE_DISABLE_FEATURE_FLAGS` or
`DISABLE_GROWTHBOOK`. Claude Platform on AWS and Claude Models on Google
Cloud (Anthropic managed) need no flag. An `ANTHROPIC_BASE_URL` gateway must
pass the advisor tool on intact, and a Fable advisor needs Fable access and,
on plans that bill Fable to usage credits, the consent `/model fable` asks
for; the card says both. An `advisorModel` already set gets a card that
advises nothing, unless one of those stops it loading, its value is no model
name Claude Code recognizes (an alias, or a Claude model ID of a family that
can advise; the card names only its kind, never the value, which could be a
pasted credential), the main model takes no
advisor, or Claude Code's [pairing table](https://code.claude.com/docs/en/advisor#choose-an-advisor-model)
rejects the pair; then it says so and offers no edit. The table is checked for
a full model ID such as `claude-sonnet-5-5`, in any case and with or without a
`[1m]` or `[2m]` suffix, as Claude Code reads it. An alias such as `opus` resolves
to a version that changes with Claude Code releases, so only a Fable main
model, which takes no other family, judges one. A blocker in the settings
read doesn't stop a session that set the advisor elsewhere, so the card names
any advisor calls the window recorded beside it.
The current table includes explicit Opus 5.6 and Sonnet 5.6 rows. Sonnet 5.6
accepts Opus and Sonnet 5.6 or later, while Opus 5.6 accepts Opus 5.6 or later.
Both accept Fable, and models outside those rows are rejected or unjudged as
the table specifies.

Claude Code disables a set `advisorModel` that the
[`availableModels` allowlist](#model-allowlist) blocks, so the card says no
advisor would load and names the setting that excludes it. A suggestion the
list blocks is not offered, and the card says so. When the list permits only
some versions of the suggested alias's family, such as `claude-opus-5` for
`opus`, Claude Code runs the alias on the newest of them on the Anthropic API,
so the card still offers it and says so, unless the pairing table takes none
of those versions for the main model. A suggested advisor is weighed against
the list of every profile its edit reaches, such as one that reads the
edited file as its project's and sets no `advisorModel` above it, each
paired with that profile's own main model. A rebuilt card, after a yes to the
Main-session default card's edit, follows the same rules, and a set alias
narrowed to versions the table doesn't pair is advice with no edit.

### Model allowlist

Claude Code's [`availableModels`](https://code.claude.com/docs/en/model-config#restrict-model-selection)
restricts the models a setting can name. The model cards read it where the
advisor is read. A list in the managed settings file applies on its own;
otherwise the user, project and local lists are concatenated. Claude Code
takes one managed source, so a nonempty admin-console cache replaces the
managed file, whose `availableModels`, `deniedModels` and
`availableModelsMatch` then apply nowhere, while user, project and local
lists still do. An empty list
blocks every model a setting names. An entry is a family such as `sonnet`, a
version prefix such as `claude-opus-5`, which also permits the IDs that
extend it, such as `claude-opus-5-5`, or a full model ID; a version prefix or
full ID in a family turns off that family's own entry. A family alias whose
family the list narrows that way runs on the newest version the list permits.
The [Main-session default](#main-session-default) card resolves a `model`
alias the same way, judging one such as `opusplan` by its family: to the
newest version the list names exactly (a dated snapshot counts) when no
version prefix of the same or a newer major could reach past it, else to the latest session's recorded version when the list
permits it. A version prefix may reach versions token-max doesn't know, so
under one of the same or a newer major with no permitted recorded version, or
a list that blocks the alias's family, the default is unknown: that card is
left out, and the Advisor model card says why.

A list in the admin console's settings, which Claude Code caches in
`remote-settings.json` in its config directory, outranks the managed file.
token-max sees only that the cache sets one, and doesn't resolve it, since
the cache may be stale, so the cards still offer their change and say the
list is unknown. So do managed `deniedModels` and `availableModelsMatch`,
which hold back models the list permits, or a cache that sets them, a cache
that can't be read, a list that is not a
list of model names, and an entry token-max can't match to a model, such as a
provider's model ID, which the card never quotes, since it could be a pasted
credential. MDM profiles, the registry and `managed-settings.d` are
not read.

T3 Code picks each thread's main model, so T3 instances get no card; when an
enabled one reads the same settings file, the card says each of its threads whose model
and provider take the advisor would use it, unless the instance's launch arguments, secret
environment or machine policy, which token-max can't resolve, override that
file.

When an advisor is set or a request recorded an advisor call, `doctor` shows
an `Advisor model` line: how many calls ran on how many requests, on which
models, and what the advisor iterations alone cost at API prices over the
window, which `--details` breaks out with what could not be priced and what
was assumed. Like the subagent lines it is evidence with no verdict, since the
advisor's alternative is a stronger main model, which a replay can't price
the work of. A T3 instance's threads' calls count on the line whose
`advisorModel` its settings file owns; an instance with no such line, as in a
scan of only `--t3-dir`, or whose launch settings token-max can't resolve,
gets a line of its own with no card, as does one
removed from T3's settings whose history the window still holds. A request that names
profiles on two lines, as when two config roots read one `projects/`
directory, counts once, on a shared line that says whose it was is unknown,
and each line it touches says how many of its requests moved there. So does a
request on a T3 instance's own line whose owner T3 could not settle, such as a
native session in a scan of only `--t3-dir`.

## Messages from other sessions

Each Claude settings file gets one `Messages from other sessions` line: what
the turns that messages from your other Claude Code sessions started in an
idle session cost over the window, how many such messages arrived, how many
more arrived between tool calls of a running turn, the current
`crossSessionInbound` value and the file that sets it. Claude Code starts a
new turn for a message to an idle session, which resends the whole
conversation, and a break past the cache TTL makes that turn a cache miss
([costs doc](https://code.claude.com/docs/en/costs#why-usage-climbs-in-a-long-session)).
An idle notice another session sends back when asked with `notify_when_idle`
counts as a message. A subagent's report to its own session is not one: no
setting gates it.

`crossSessionInbound` set to `refuse` drops each message, and `hold` shows it
as a notice and keeps it undelivered until an `accept` applies
([settings reference](https://code.claude.com/docs/en/settings-reference#crosssessioninbound),
[cross-session messaging](https://code.claude.com/docs/en/cross-session-messaging#control-inbound-messages)),
so the cost is every request of those turns, the subagents they started
included: the work done in them is what the setting trades. With no value
set, Claude Code decides per message from the two sessions' permission modes,
holding one only when one session bypasses permission prompts and the other
does not, so the line shows `unset, by permission mode` rather than `accept`.
Messages read between tool calls are counted but not priced, since what one
added to its turn cannot be told apart.

The line is evidence, never a recommendation: its dot is dim, with no
verdict, and it never changes the exit code or offers a change. Sessions that
coordinate, such as an orchestrator and its workers, depend on these messages,
so a high cost per message is no reason to stop them. Codex has no such
setting and gets no line. See
[Messages from other sessions](semantics.md#messages-from-other-sessions).
