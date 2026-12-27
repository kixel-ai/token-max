# Replay semantics

- [Shared component measurements](#shared-component-measurements) · [MCP exposure and instruction budgets](#mcp-exposure-and-instruction-budgets)
- [Compaction windows](#compaction-windows) · [Native idle compaction](#native-idle-compaction) · [Keepalive pings](#keepalive-pings)
- [Auto memory](#auto-memory) · [Background generation](#background-generation) · [Speed controls and premiums](#speed-controls-and-premiums)
- [OpenCode](#opencode) · [Antigravity](#antigravity) · [SSH hosts](#ssh-hosts) · [Session ownership](#session-ownership) · [Transcript audit](#transcript-audit)
- [Transcript retention](#transcript-retention) · [Bash timeout cap](#bash-timeout-cap) · [Main-session effort](#main-session-effort) · [Subagent models](#subagent-models)
- [Fable weekly use](#fable-weekly-use) · [Advisor model](#advisor-model) · [Messages from other sessions](#messages-from-other-sessions)

Checks and context rows resolve per line, not per profile: a line is every
selected profile whose setting the same settings file owns, after symlinks
resolve. Each check replays the union of its line's requests, keeping each
session's history separate, under the controls of the line's first profile,
and lists every covered profile in `profiles`. A profile whose setting a shell
variable, a project, local or managed file, or T3's thread selection decides,
and every setting of a disabled or unresolved T3 instance, is a line of its
own. A check that replays other controls, such as the cache TTL under the
compaction, idle and keepalive checks and the Bash cap, also needs the line's profiles to
share those controls' owners and values, so a source with caching off or its
own TTL is a line of its own. A request with profiles on several lines counts on each of them, as each
profile's check counted it before; ambiguous provenance outside a line keeps
its uncertainty. One window serves the whole line: its default start is the
latest change among the line's sources. A piece of context sent by several
sources proves nonuse when any of them sent it from its first request.

Throughout these checks, Claude Code uses one managed source per profile.
A nonempty `remote-settings.json` object in its config directory replaces the
platform's `managed-settings.json` entirely. The scan skips that file even if
it is malformed. An absent, empty or unreadable cache leaves the file in
place. A cached key makes the control that reads it unknown because the
cache may be stale. Other controls still resolve from the remaining sources.
This applies to native and T3 profiles, including project settings, provider
pricing, main and subagent cache lifetimes, compaction, idle, fast mode,
background work, Bash and MCP limits, retention, plugins, subagent defaults,
`crossSessionInbound` and the switches kept under `--defaults`.

The reader freezes every selected file's length during discovery before parsing
any transcript. It streams one newline-terminated JSON record at a time. Raw
objects live only through that line's normalization; retained data contains
counts, opaque identities, times, whitelisted structural metadata, and the first
sentence of each description a skill or tool ships, which is configuration. A file
that disappears, changes identity or shrinks fails. Appended bytes are outside the
snapshot. A Codex rollout archived mid-scan is the one move followed: discovery
takes the rollout of the same name from that home's `archived_sessions`, and the
reader, which keeps naming it by the path discovery found, only the same file by
device and inode, no shorter than its snapshot. One found at both paths counts once.
A line longer than 256 MiB is never held whole: it is skipped as unreadable,
and since it could have named any feature, no feature counts as unused on that
file's evidence. It could also have changed the model, so the requests after it
stay unpriced until a readable record names their model again. A settings,
config or Git metadata file is read only when it is a regular file of at most
64 MiB (512 MiB for the Claude Code state file a profile uses, such as
`~/.claude.json`, about the longest string Node holds, whatever another file's
name); a named pipe, a device or an oversized file is rejected rather than
hanging the scan or exhausting memory. A rejected or malformed Claude Code or
Codex project-level settings file, such as a checkout's `.claude/settings.json`
left mid-merge with conflict markers, is left out rather than failing the scan:
the report counts it under "Left out or assumed" and `--details` names it under
"Coverage limit". That project's requests are still priced from their
transcripts, but what its settings decide there (speed, background features,
idle compaction, cache lifetime, subagents, and for the latest session's
directory memory, effort and the model allowlist) reads as unresolved, and a
Codex file that can't be read counts among those that may set the turn-end
threshold, the instruction budget, memories and the model. It doesn't hold back
switches in the user's file, which elsewhere in the profile still apply. An
OpenCode project settings file that can't be read leaves the MCP servers and
skills under that project with no switch and names the project. Any other rejected file in a project, and a
user, profile or active managed settings file or the Claude Code state file, still
fails the scan. An
OpenCode permission pattern or action over 4096 bytes leaves the skill it could
match unresolved. Of the process environment, only the
variables some reader reads by name are kept, and the environment readers
resolve from settings files' `env` blocks keeps only those too, so a
credential such as `ANTHROPIC_API_KEY` in the shell never enters a scan; a
settings file is still parsed whole while it is read.
The report counts skipped lines, and `--details` the files with a deferred final line. Metadata storage grows with requests/events, not transcript text.

Records whose timestamp proves they precede `--since` stay outside selected
billing and usage coverage. Claude requests and compaction boundaries are retained
separately in `Scan.cache_context` for predecessor, bracket and summary-link evidence,
and user prompts for per-session thresholds such as a recap's three turns.
`Scan.since` records the billing selection; checks inherit it, and a comparison
cannot expand an already filtered scan to an earlier billing window.
Invalid pre-window usage becomes an unknown cache state, never a billed estimate or
silently discarded attempt; it does not fail selected billing validation. Selected
usage errors fail the scan. Requests linked across the window use their recorded
start time, so a completion after the boundary does not move old work into billing.
Context records still establish subsequent model/client metadata. File dates and
modification times cannot prove that all records precede the window, so
`token-max sessions --since` picks the transcripts it reads by their record
times, adding each transcript that shares an identifier the reader joins on with
one it reads, and prints what reading every transcript would. A complete
line that is not a JSON object cannot prove its timestamp either; it is skipped and
counted, and its usage is missing, wherever it falls. Each counts as one unpriced
pair in its profile's paired comparisons, so many such lines block a verdict. Real histories contain such
lines from truncated Codex records that were later rewritten and from interleaved
concurrent Claude writes. Diagnostics never quote JSON parser errors. Unexpected normalization
exceptions remain internal errors, distinct from malformed JSON/UTF-8 and explicit
invalid metadata. The CLI sanitizes internal failures.

Claude assistant entries sharing a message identity are usage snapshots. They are
merged, never summed. `api-request.id` links through assistant `requestRef` to
source and actual request-start time. Unlinked API requests remain explicitly
unpriced: they might have failed, still be running, or have hidden usage. Their
absence of assistant usage is not zero spend. Nested subagent filenames distinguish
separate conversations even when their parent `sessionId` is the same.

Claude's top-level usage overlaps message iterations and omits compaction and
advisor iterations. An absent or empty iteration list uses the top-level usage;
an empty list is a valid older client shape, not zero spend. When nonempty
iterations exist, pricing uses that list alone, with
each iteration's model. Advisor service tier is independent; an omitted tier is
standard unless an executor iteration on the request (its message iterations, or
its compaction ones when it has none) records another tier, or one records none and the request is not priced as Anthropic's API, as
[Advisor model](#advisor-model) explains. Unsupported iteration kinds stay unpriced. These semantics come from
[threshold compaction](https://platform.claude.com/docs/en/build-with-claude/compaction-threshold)
and [advisor billing](https://platform.claude.com/docs/en/agents-and-tools/tool-use/advisor-tool),
checked 2026-11-07. The metadata-only local sample had 4,180 usage records whose
top-level counters equalled their nonempty message-iteration counters. That
sample missed valid empty lists and does not establish a complete host audit.
All committed fixtures are synthetic.

Claude assistant records may include `promptCacheRequested`, which is retained as
the request's requested 5m or 1h lifetime without retaining message text. For a
known current Main or Subagent TTL, a selected request whose requested lifetime
or unambiguous cache-write lifetime differs is treated as potentially bypassing
that setting. The TTL check holds such parts at their recorded lifetime in both
counterfactual replays. A reversal, tie, or loss of a priced winner downgrades
the check to advisory and clears its recommendation, so `doctor` cannot apply a
direction that depends on unowned traffic. With `--defaults`, this classification
is disabled because the simulated setting is not the setting that produced the
transcript. When both replays agree, the normal verdict remains available and
the mismatch-fixed range is shown by `--details`.

When a subagent compacts, Claude Code (seen in 2.1.322) copies its last assistant
records into the continuing transcript with the same message ID and `requestRef`,
zeroing the four top-level counters but keeping `output_tokens_details`,
`cache_creation` and `iterations`. Usage whose four counters are all zero while a
thinking or cache-lifetime count is nonzero is read as unknown, not zero: the
original record supplies the counts when it is on the host, and the request stays
unpriced when it is not. Gateway requests to `devin/claude-*` models (seen
in Claude Code 2.1.346) record a nonzero `cache_creation_input_tokens` with both
`cache_creation` lifetimes zero; that split is read as unknown, so the writes stay
unpriced. Any other disagreement between a total and its subsets still fails the
scan.

Codex `token_usage_record.usage` is individual response usage, deduplicated by
`response_id`. Each record is priced on the `model` it names (Codex 0.174.0 and
later): the sampling model, or the turn-start model for a compaction, so a mid-turn
model switch is priced on the model that served each response. A record without a
model, like every older `token_count` record, takes the current model from
`turn_context` or applied thread settings. Only the model follows the record; its
effort and requested tier stay the turn's. `turn_token_usage` and `thread_token_usage` are cumulative.
Overlapping `event_msg.token_count` records are removed by matching cumulative
thread usage, not added again. Older records use `last_token_usage` where present;
otherwise only verified differences between successive cumulative counters are
used. Repeated totals add nothing. A first total or reset without a per-request
last usage stays unknown. Inherited response identities deduplicate across files. Legacy records with a
recorded turn identity also deduplicate copied counters across changed session
metadata. Without a response/turn identity, copied legacy history cannot be
proved identical from timestamps and token counts alone; the session-scoped
fallback does not claim a complete fork-history deduplication.
The [Codex protocol](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/protocol.rs),
inspected 2026-11-07, defines these counters and their accumulation.

Counts are measured evidence where individually recorded; cumulative differences
are estimated and unverifiable deltas are unknown. Costs are estimates at the
rates of the catalog the report names: the models.dev snapshot the build bundles,
or a `--prices-file`. Missing costs have both a known subtotal and
an unknown total, with reasons. An internal model is never replaced with a public one.
A Claude profile with a custom `ANTHROPIC_BASE_URL`, such as a gateway or proxy,
still speaks the Anthropic API and is priced as the public Anthropic API
equivalent. A Codex request through a custom `[model_providers.<id>]`, such
as an OpenAI-compatible proxy, records that provider's ID; when neither the
catalog nor the bundled models.dev snapshot lists the ID, the request is priced
as the public OpenAI API equivalent of its model, with OpenAI's context and
service-tier rules, and says so in its assumptions. This reads only the
recorded ID, so it holds after `config.toml` drops the provider. A provider
models.dev lists, such as `azure` or `openrouter`, keeps its own catalog
prices, even when a `--prices-file` lacks it, and its model stays unpriced
there. Speed settings on a custom provider stay unresolved.
Unsupported providers/tiers are not assigned standard rates.
Without historical endpoint metadata, a standard Claude profile uses an explicitly
labelled public Anthropic API equivalent. Conflicting provider conditions on a
shared history stay unknown. Historical spend is never assigned to all aliases.

OpenAI input includes cached reads and writes; output includes reasoning. On
GPT-5.6 and later GPT families, recorded writes replace ordinary input at total
rates of 1.25x for 30m and 2.5x for Responses-only 12h. Missing write counters, or a split
that names only one lifetime, stay unknown. An unsplit recorded write count uses an explicit default-30m assumption;
12h attribution is unknown, not derived from the catalog's single write field.
Earlier GPT models have no additional write charge. ChatGPT credits charge no
separate cache write ([Codex pricing](https://learn.chatgpt.com/docs/pricing),
checked 2026-11-14); replays keep the API write rate, and Codex compaction and
keepalive lines say so. The
[OpenAI caching guide](https://developers.openai.com/api/docs/guides/prompt-caching),
checked 2026-11-07, documents the subset and lifetime rules. For catalog entries
with the legacy `context_over_200k` field and no `tiers`, the GPT models `threshold` in
`src/prices.rs` lists use the documented 272,000-input threshold, including reads and writes. Where
the entry also has `tiers`, as most OpenCode and Gemini ones do, the tiers price
the request. A tier that contradicts a documented threshold fails pricing. The full request is repriced when a
counterfactual crosses a tier. See [OpenAI pricing](https://developers.openai.com/api/docs/pricing).

Google's [Gemini API pricing](https://ai.google.dev/gemini-api/docs/pricing) and
[Vertex AI pricing](https://cloud.google.com/vertex-ai/generative-ai/pricing), checked
2026-12-26, list introductory global rates for Gemini 3.6, 3.7 and 3.8 Flash through
December 31, 2026, then list $1.50 input, $7.50 output and $0.15 cache-read per million
tokens from January 1, 2027. Requests before the UTC date boundary use the introductory
rates, and requests at or after it use the catalog row. This rule applies only to the
`google` and `google-vertex` providers and only when their loaded row still exactly matches
the known post-transition rates. An older or edited `--prices-file` keeps its own rates, so
it is never halved twice or overwritten. Google Flash aliases and other Gemini models whose
published tables do not give this dated schedule stay at the loaded catalog rate. The
catalog does not publish a Google cache-write rate, so no cache-write charge is invented.

Claude ordinary input, reads, and writes are disjoint in the wire format; the
reader normalizes their sum as total input. Five-minute writes use the catalog;
one-hour writes derive the documented 2x ordinary-input rate. US inference uses
the documented 1.1x multiplier. Recorded fast Opus 4.8 and 5.x iterations, plus
Fable 5.2, use the documented 2x factor across the full context window. The
same rate applies to Claude requests on Google Cloud's Agent Platform, whose
catalog rows may carry an `@default` or dated suffix. Opus 4.8 no longer
activates a saved `fastMode` preference, and Fable requires an explicit `/fast`
command, so current-setting estimates leave those requests at standard speed.
Other speed/tier combinations remain unknown. Absent geography and the older `not_available` sentinel use the labelled
global API-equivalent assumption, without claiming an observed region. Server web search adds its public per-search fee on the Anthropic provider; elsewhere the fee is unknown, so the request is unpriced. Web fetch has no extra
fee. Code-execution charges remain unknown without runtime, tool version, and
free-allowance evidence. Client-side calls add no separate server-tool charge.
These rules and Haiku 5.5's 100,000-input threshold are from
[Claude pricing](https://platform.claude.com/docs/en/about-claude/pricing), checked
2026-11-07. The fast-mode and settings pages above were checked 2026-12-24 for
the saved-preference and recorded-speed rules. A Claude message or compaction iteration that records no service
tier, as through some gateways, is priced at standard, with that assumption on
its line, only when its request is priced as Anthropic's API (a custom
`ANTHROPIC_BASE_URL` included) and no iteration of it records another tier;
otherwise it stays unpriced, never silently assigned a price. A compaction
boundary with no linked summary borrows pricing metadata from the preceding
reply's merged billing iterations, including tier and fast speed recorded only
on an iteration. A nonstandard executor tier takes precedence over Standard,
and a tier with no supported rate leaves the proxy unpriced. Unknown iterations
attributed to a summary stay unpriced, claim the summary's boundary when they
are the only candidate, and do not count as conversation turns. Doctor's
auto-compact window and keepalive evidence disclose when the recommended
comparison assumes Standard rates, including the idle-compaction alternative
for keepalive. The replay details and `vibes`' window cap also state the
assumption when they price a charge this way. Compaction calibration keeps a
summary priced this way apart from one whose tier leaves it unpriced.

The Claude TTL check independently replays main and outside-main requests at 5m
and 1h. In 5-to-60-minute gaps, a 1h prefix would need rewriting at 5m; a 5m rewrite
can read the surviving prefix at 1h. Reuse is limited to the preceding cached
prefix; newly appended tokens still need writing. Recorded 5m reads in such a gap
are preserved as evidence of an externally warmed prefix. First visible requests
keep observed reads. Borrowed TTL splits on estimated attempts never establish
observed warmth; replay applies the chosen lifetime to their estimated geometry.
Cache histories are separate by model, speed, provider,
conversation, agent and part kind; compaction boundaries reset them, including copied
boundary origins. The lower aggregate estimate decides the winner,
even if most periods prefer the other TTL. A cold-prefix sensitivity and numeric
reuse break-even accompany the estimate and do not veto it.

Scenarios are compared part by part. The decision sums the difference over parts
priced under both options and extrapolates it to every part, priced or not, by the
priced parts' mean: $950 measured on 95% of the parts reads ~$1,000. Unreadable
transcript lines count as further unpriced parts. Each scenario's cost and the
saving get their own margin of error: a 95% interval's half-width for a total
estimated from a simple random sample of the parts, with the finite-population
correction and the Student-t value for few priced parts, from the spread of that figure's per-part values among the priced
parts. It is a statistical estimate under the assumption that unpriced parts
resemble priced ones, not a bound, since an unpriced part has no price to bound
it by. One priced part leaves no spread, so its margin is unknown. The sign of
the extrapolated saving picks the winner whenever any part was priced; with none
priced, the check stays unknown. `coverage` gives the priced and total part
counts, and the TTL result adds the 1h saving, extrapolated the same way, so a
kept setting can state its margin. Scenario totals that include unknown charges
keep their reasons beside the extrapolated comparison.

The maintainer's [B1 cache-state decision](https://github.com/kixel-ai/token-max/pull/3#issuecomment-6710296074)
uses explicit known, estimated and unknown predecessor states. A recorded cache
touch establishes a known prefix in its fully resolved cohort; supported attempt
estimates establish estimated prefixes. Unsupported attempts preserve the previous
state and add an unknown possible touch, rather than silently clearing or renewing
it. Missing model/provider/speed/kind/agent spans every compatible cohort. All parts
inform cache state before the selected bucket is charged; unknown attribution
can affect either bucket when its role is unresolved. A known subagent remains in
the outside-main bucket even if its iteration kind is unknown. Selected parts with unresolved bucket attribution remain
unpriced in both conditional comparisons, whose request counts/fixed costs must
not be added. A later touch in a fully resolved cohort supersedes earlier alternatives
in that cohort, while a zero-cache
request cannot renew or erase an older cached prefix. Pre-window states are replayed
without charging them or adding them to the selected request count.

Cache evidence records predecessor request/part IDs, times, state and the outcome
of each uncertain or estimated transition. Each predecessor separately records
whether its prefix is measured, estimated or unknown and whether its cohort is known, so an estimated
prefix with missing cohort metadata retains both facts. Witnesses cover the latest possible
expired/recent predecessors and the prefix extrema in the 5-to-60-minute range;
they are not a duplicate inventory of every attempt. Every original attempt stays
in the scan. Unknown prefix lengths are evaluated at the conversion extrema, not
assigned a billed point estimate. If possible predecessors imply different cache
reads/writes, only that part's comparison stays unpriced, with no invented cache
subtotal for the request. If the geometry is invariant, the comparison can be
priced while predecessor attribution remains unknown. This is an evidence test,
not a demand that every sensitivity scenario favor the aggregate winner.

The cache comparison contains cache charges. The fixed cost contains ordinary input,
output, server fees, unmatched summary proxies and the unknown summary of a linked
request that recorded only advisor calls. TTL changes preserve total
input/context tier and output under the fixed-behavior assumption, so these fixed
terms cancel even when their price or token count is unknown. Full scenario totals
stay unknown with the reason. Recorded zero cache reads/writes need no cache price;
missing cache counters cannot be cancelled as if they were zero. An unsupported
model/context tier needed for nonzero cache charges keeps the comparison unpriced.
Mixed agent/source TTLs preserve the available history; a transition is inferred
only within a source/agent/model cohort, with no conflicting latest cohort TTLs.

The maintainer's [unlinked-attempt policy](https://github.com/kixel-ai/token-max/pull/3#issuecomment-6709040500)
allows evidence-backed estimates with sensitivity and preserves unsupported cases.
An API attempt can receive a comparison-only input estimate from its immediately
adjacent measured requests in the same conversation/file. Identical input/cache
geometry supports copying that geometry. Growing input and cacheable lengths also
support a conditional retry estimate when the entire bracket spans less than the
shortest documented cache lifetime, five minutes, and the next measured read is
positive and contains at least the preceding cached prefix. That preceding prefix supplies
warm reads; the additional next-request reads supply estimated writes at the TTL
being replayed. The next request's own new writes are excluded from the attempt's
input, with its ordinary-input count assumed unchanged. Thus estimated cacheable
length equals the next measured read, not its read plus new write. Estimated total
input must not shrink below the preceding input. It does not invent an observed
write split. The lifetime is a cache constraint, not a claimed retry timeout or
proof of retry identity, actual billing or absence of another cache warmer.

Model, source, provider, agent, version, client entrypoint and profile provenance
must agree, and recorded pricing hints must not contradict the measured requests.
Recorded compaction boundaries interrupt estimation; entrypoints are compared
directly. Claude does
not record a complete settings-change history; matching observed metadata cannot
prove that unrecorded controls stayed unchanged. Consecutive unlinked attempts,
missing brackets, shrinking geometry, inconsistent warm reads, expired growing-context brackets and
differing attribution remain unsupported. A usage estimate records the bracket
request IDs, estimated input geometry, recorded output limit when available,
assumptions, and reasons. Equal counts do not prove equal content or prefix identity.

The point estimate conditionally assumes one billed attempt with the bracketed
input geometry. Output is not imputed; its unknown charge stays fixed. The original
request usage, missing-usage coverage and historical spend remain unknown. Separate
no-billed/cache-affecting-attempt and cold-cache-input sensitivities replay the
whole sequence, including subsequent reuse. They show how billing/cache assumptions
can change the winner, not guaranteed bounds on hidden work, retries or changed
context. Estimated pre-window cache seeds that affect a selected request remain
in provenance and sensitivity; their own charges and request counts stay outside
the selected window. Sensitivity does not veto the aggregate estimate. Unsupported cache inputs
remain unknown and block only their affected comparison. No attempt is silently
excluded or assigned observed zero billing.

Current TTL resolution follows disabled caching (no TTL), force-5m, bucket
environment, bucket setting, enable-1h, then defaults: 5m for subagents, and for
a main bucket on a cloud provider: any of the `CLAUDE_CODE_USE_*` provider
variables `--defaults` keeps, with a true value. Shell overrides apply only to the active config root;
each profile's settings environment is read separately. Whether a main request
is within a Claude plan's included usage or paid by usage credits is not
inferred from credential files, so its unset default is unknown, and the line
names both defaults, unless `doctor` asked how the profile pays
(`DiscoveryOptions.billing`): a plan answer resolves the unset main TTL to 1h
and an API answer to 5m, as a current value whose reason says it was answered. A decided replay still recommends setting the winner: it
matches one default and replaces the other, so `savings_usd` stays null and the
line shows the replayed gap as an upper bound. An API key in the environment does not prove that Claude
Code accepted API billing. User settings and the active managed file
retain the supplying file as owner, including settings-provided environment
variables. A cached TTL key leaves its bucket unknown, and a shared caching
override in the cache affects both buckets. Beyond the admin-console cache
and the managed file, this check inspects no other managed sources; this is a
conditional replay of the observed files, not proof of effective organization
policy. See [managed file locations](https://code.claude.com/docs/en/managed-settings),
checked 2026-11-07. Agent frontmatter, project/CLI controls, cloud/gateway
support, and server-controlled helpers can override a profile default. The latest
recorded client version is the labelled applicability assumption; versions absent
or before 2.1.242 stay advisory. See
[Claude cache controls](https://code.claude.com/docs/en/prompt-caching), checked
2026-11-07. There is no Codex TTL-setting recommendation.

Compaction boundaries are structural events, never billed requests. Explicit
request references associate usage; a unique summary since the preceding boundary
can receive labelled sequence attribution. Linked usage is already in request
costs and is never added again. An unmatched Claude boundary gets one separate
estimate using `preTokens` as ordinary summary input and `postTokens` as an output
proxy, with the preceding model/tier/provider assumption from that file's
metadata, even before `--since`. Pre-window boundaries consume their summary
claims and update attribution limits in the same order as a full scan; only selected
boundary charges are emitted. Stable boundary identities deduplicate copied
boundaries across changed session metadata; their observed conversation/location
aliases remain available for attribution and cache invalidation. Warm reads can cost less;
cold writes can reach 2x input, before unknown system/tool/instruction overhead.
The proxy is included once in each outside-main TTL scenario, separately from
subagent request totals. Unknown timing and missing write splits prevent inventing
a TTL-dependent summary split. Missing proxy sizes remain unknown.

The earlier local metadata scan found auto/manual boundaries but no idle notices.
The native v2.1.316 informational-notice shape is now verified from the installed
provider binary and recognized as described below. `precomputed` remains an undocumented candidate. Boundary time and
duration cannot establish generation time; absence of a boundary in a final idle
period does not prove that no summary was generated or charged. Later checks must
keep these limits when interpreting eligibility and final periods. No observed
idle fixture or reproducible historical billing total is claimed.

## Compaction windows

Each effective setting key gets one aggregate comparison across its affected
models, so shared global/environment controls cannot receive conflicting changes.
Window comparisons reuse the TTL check's cache replay, input estimates, price
components, deduplicated histories and summary attribution. They run after the
recommended TTLs. Their baseline applies the current explicit window to the same
selected requests; it does not present savings from an older, larger historical
window as savings from today's smaller setting. The comparison starts at explicit
`--since`, or available selected history after any inferred TTL transition.
Pre-window usage may calibrate geometry and cache evidence but is never charged.

Claude's current environment, user file and managed file resolve to the owning
window control. Per-model values override a global value within one scope; a
higher scope's global value beats a lower scope's per-model value. Dated native
model IDs share the undated row, with exact matches preferred. The latest recorded
client version is the applicability assumption.

When no setting names a window, each model the profile used gets Claude Code's
tuned window, owned by that model's `modelSettings` row because the defaults
differ by model. The profile's controls and each recorded directory's, which
idle and keepalive read, are tuned under what sizes the model's context there.
`CLAUDE_CODE_DISABLE_1M_CONTEXT=1` holds every model at 200k,
except an unrecognized ID that honors `CLAUDE_CODE_MAX_CONTEXT_TOKENS`.
A window sized by either variable is owned by the row under that variable and
value, so directories sized apart never share a replayed window.
The latest recorded automatic, non-idle boundary comes first, including
one before `--since`. It must match the install's latest recorded version and
client, the model, and the current window settings. As a conservative cutoff,
the session must start after the latest settings-file modification, even if
the file was last changed for another reason. An explicit
window or percentage override cannot supply evidence for the unset default.

Without a matching boundary, native-1M models (Fable, Sonnet 5 and later,
Haiku 5.5, and Opus 4.7 and later) use the documented pre-2.1.334 trigger
near 967K. Starting with 2.1.334, Claude Code began rolling out a 400K default
window with a trigger near 367K. Third-party provider or telemetry opt-out
settings can establish that the rollout applies. A custom base URL alone
does not establish enrollment or reveal a lower limit imposed by the gateway.
A recorded scheduled or self-hosted client uses the 1M window. Ambiguous
hosted clients, missing versions, and unconfirmed rollout enrollment leave
the trigger unknown. A session starting above 400K may have resumed a long
conversation, which keeps 1M until it compacts. A version change within the
conversation marks a new launch. A latest request above 400K can also follow
a same-version resume. An initial request above
about 180K can contain enough fixed instructions and tools to raise the
window. Aggregate token counts cannot isolate that prefix or recover the
raised trigger. If installs share a setting, they must agree on the trigger
to establish a baseline.
[Claude model configuration](https://code.claude.com/docs/en/model-config#default-auto-compact-thresholds)
[Claude Code 2.1.334 release notes](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21334)

Older known models default to 200K unless a recorded input above it suggests
an unrecorded `[1m]` launch. Starting with 2.1.223, Claude Code proactively
compacts unrecognized IDs at their assumed context. It assumes 200K before
2.1.323 and 1M from 2.1.323.
`CLAUDE_CODE_MAX_CONTEXT_TOKENS` declares the context for unrecognized
custom IDs. Bare unknown `claude-` IDs honor it from 2.1.324 only. A
`[1m]` selection takes precedence over the declaration unless the 1M
opt-out applies. A `[1m]` selection establishes context size, but the trigger
still needs a recorded boundary. An opaque provider pin, alias mapping, or
unknown version can also leave context size unresolved.
[Unknown-model settings](https://code.claude.com/docs/en/model-config#which-ids-claude_code_max_context_tokens-applies-to)
[Claude Code 2.1.223 release notes](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21223)
[Claude Code 2.1.323 release notes](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21323)

An explicit window takes precedence over the tuned default. Claude Code caps
it at the model's context window when that context is known.
The report names both the setting's
value and the capped window. A capped user or managed global window is owned by
the model's `modelSettings` row, the only setting that changes it alone; a
capped environment or T3 window applies to every model, so it stays advisory.
Either owner then names what caps it, the variable and value or the cap itself.
Window controls require v2.1.288; environment suffixes (`k`, `m`) require
v2.1.304. Project, launch and per-agent overrides remain an explicit limitation of
the observed-file analysis. See [Claude model configuration](https://code.claude.com/docs/en/model-config#context-window-and-auto-compaction)
and [settings reference](https://code.claude.com/docs/en/settings-reference#modelsettings),
checked 2026-11-07. Disabled compaction stays advisory.

When the current window is larger than a priced candidate, the text report also
cites Anthropic's guidance that accuracy and recall degrade as context grows
([context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows),
[compaction overview](https://platform.claude.com/docs/en/build-with-claude/compaction),
checked 2026-11-11). The guidance is advisory: it adds no size cutoff and puts
no dollar value on quality.

Codex's explicit `model_auto_compact_token_limit` is a total-context threshold by
default. An unset limit, unresolved named profile, or `body_after_prefix` scope
stays advisory; the latter is unpriced because a total-context replay would model
the wrong control. See [Codex configuration](https://developers.openai.com/codex/config-reference),
checked 2026-11-07. Compacted output can retain items beyond the summary, so summary
output tokens are not used as the resumed prefix. See [OpenAI compaction](https://developers.openai.com/api/docs/guides/compaction),
checked 2026-11-07.

Candidate windows use catalog tier boundaries, the current explicit limit,
and cohort median resumed-prefix sizes plus ordinary input, within provider bounds.
Claude also includes its documented 100k minimum. If every recorded
provider/model on the line has a catalog price without a context tier, the
replay also tries the quarter, midpoint and three-quarter points of the range
of recorded conversation input sizes in the comparison period. The range uses
inputs above the largest resumed-prefix candidate below the current threshold,
and below the current threshold, within provider bounds. The range needs at
least two distinct sizes, and equal windows are deduplicated. This finite search
samples integer thresholds. It evaluates only earlier compactions; lost historical context
cannot be reconstructed to price larger windows. Every observed compaction remains
once, whether linked usage or an unmatched proxy, including when an earlier pass
might replace it. Those replacement effects are not claimed as observed savings.

Before an affected request, a modeled pass reads the entire estimated context at
ordinary input rates and writes the median observed summary output in a matching
model/provider/agent/tier/speed/geography cohort. Its resumed cache prefix uses the
median first post-boundary prefix, which can contain instructions, retained items
and new context. Window, idle and T3 replays share this calibration; idle and T3 also
match the client and its version, and a boundary recorded more than once calibrates
from its last record. Added passes require linked billed summary output.

[Claude Code 2.1.341](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21341)
removed the draft pass. When every install sharing the window setting last ran
2.1.341 or later, window replay prefers direct summaries within each matching
cohort, including for resumed prefixes and sensitivity estimates. The billed
summary request supplies the version, or the boundary if the request has none.
A cohort with only older dated samples uses them with an explicit assumption.
Unknown versions cannot establish either group. Older or unresolved installs
keep the pooled calibration. Observed charges stay in the baseline throughout.

Claude `postTokens` remains
a proxy only for unmatched observed charges in the baseline; it cannot
establish output size for calibrating additional passes. Disagreeing summary-model
attribution leaves the affected comparison unpriced. The new prefix is cold on the resumed
request, whose charge already includes it; the prefix cost is attribution, not another
charge to add. Subsequent growing prefixes reuse only within the chosen Claude
lifetime or the documented default 30m billed Codex lifetime. A new prefix cannot
inherit external warming of the replaced transcript.

Observed boundaries reset modeled reductions. Ambiguous multipart geometry,
missing affected usage, a missing compaction sample, model/agent/provider changes,
unexplained context decreases and unsupported cache retention leave the rest of
that session unpriced under the candidate, along with any summary either window
adds there from that request on, so the current window's summary never counts
as a saving the candidate could not model. Other sessions stay priced and the
same part-by-part decision rule as the TTL check applies; an unresolved current
window control still leaves the comparison unpriced. Unchanged unknown costs
may cancel; affected input/cache prices and context tiers are repriced, including
output when its unit rate changes. Full totals keep unknown charges even when the
comparison is priced. Bracketed attempt estimates retain their witnesses and never
turn original missing billing into measured usage.

The largest positive estimated aggregate net saving selects the recommendation,
the current window winning ties; with none, the current window stands only
when every candidate was priced. A replay priced at an assumed service tier
decides only when no tier could reverse it. `vibes`' window cap is priced for
its card but is never a candidate. Cohort
maximum summary/prefix sizes and cold-summary charges are conditional sensitivities,
not vetoes or guaranteed bounds. Extra work from lost detail, file re-reads, tool
calls and changed reasoning is unmeasured. The report gives the extra dollar cost
that would erase the modeled saving. Window savings are incremental to their named
TTL baseline; separate model/check savings overlap and must not be summed. The idle
compaction on/off policy is evaluated afterward as described below.

## Native idle compaction

`idle-compaction` compares on/off at current TTL/window settings and again after
applicable TTL/window changes. Each owning idle toggle gets an aggregate delta,
on cost minus off cost, across request gaps and final observation periods.
Negative favors on, positive favors off, and exact zero is evidence for
neither, so the line stays advisory. Only the latter configuration decides the toggle. Independent savings
are not additive. Dollars are API-price equivalents, not invoices.

Current idle controls resolve user, project, local and managed settings, with
the active profile's environment applied to environment controls. Project files
are read at the recorded working directory; on Unix, `settings.local.json` is also read
at the main checkout of its Git root when that repository is user-owned and is
not the home directory. Absent directories or working-directory metadata leave ownership
unresolved. Project TTL/window owners are preserved when a profile-level change
would not override them; a conversation with changing effective policies stays
conditional. Unrecorded launch overrides and historical file contents are not
reconstructed. A historical setting event is evidence for that time, never a
current owning file. Without a recorded toggle transition, the window is explicit
`--since` or available history, labelled as replay under today's controls.

The [native settings reference](https://code.claude.com/docs/en/settings-reference#idlecompaction)
and [cache behavior](https://code.claude.com/docs/en/prompt-caching#compacting-the-conversation),
checked 2026-11-07, establish the true default, v2.1.290 toggle support,
pre-v2.1.314 feature-flag prerequisite, enabled auto-compaction, 1h main TTL and
200k default idle threshold with a 100k environment floor. Threshold tuning is
outside this check. A 5m main TTL or window at/below the threshold removes the
eligible band. SDK/headless/subagent/hosted-remote runs and active tool waits do
not become interactive opportunities. `cli` needs `repl_main_thread` provenance;
`claude-vscode` and `ssh-remote` identify supported native hosts. A Desktop label
alone does not prove local execution. Unknown versions and pre-314 flag state
stay unknown. T3 instances get their own idle comparison; an SSH host's
sessions are checked by its own scan.

The installed Anthropic v2.1.316 binary was inspected without opening transcript
content. Its native notice constructor emits `type: system`, `subtype:
informational`, `level: notice`, and either documented idle notice followed by
the exact toggle suffix. The v2.1.319 transcript writer also verifies `parentUuid`
lineage through compact-summary and attachment records. Only that shape and an
explicit lineage to an automatic boundary attribute an applied idle. Missing,
conflicting, cyclic or ordinary-message ancestry stays unattributed, rather than
tagging an older compaction by timestamp; raw notice text is discarded. `precomputed` also
appears on non-idle background compaction and cannot attribute idle generation.
No new native historical-settings or feature-flag record shape is invented.
The normalized analyzer can consume explicit historical settings evidence; absent
such evidence, native histories use the documented-trigger fallback rather than
reporting today's settings as measured past on/off outcomes.

The public trigger is about one hour, before expiry, with an open session and
awake host. Native v2.1.316 arms at 90% of the cache lifetime and refuses late
execution. Replay uses that inspected timing as its labelled point estimate and
one hour as timing sensitivity, not a configurable or documented 55-minute
policy. Request start controls cache age; active requests spanning the trigger
are excluded. Near-expiry returns retain a timing range. Boundary time and
`durationMs` never establish generation time. A recent final period is censored;
no session-end marker or closure is inferred.

Recorded applied returns use their actual summary usage/proxy and resumed reads
and writes. Known-on returned nonapplications are applied-outcome evidence,
not proof of no discarded generation. Their first request remains the baseline;
a merely long gap does not create an observed on charge. For unobserved
activation, comparable known-on returned applied fractions transfer only within
identical version/client/flag state. Finals use the same fraction, charged once
without multiplying by a second unknown stayed-open probability. Without a
comparable cohort, one open-and-awake activation is the deciding assumption.
Unlogged/discarded summary charges remain explicitly unobserved and can change
the conditional estimate; no missing boundary establishes a known zero charge.

Hypothetical summaries require linked billed output and first resumed-prefix
samples in the same model/provider/agent/tier/speed/geography/client/version cohort.
Median output and full prefix, plus measured subsequent growth, form the point
estimate; cohort maxima form size sensitivity. The full prefix includes
system/project context, retained items and new input. `postTokens` remains only
an unmatched observed summary-output proxy and cannot calibrate that full prefix.
Summary instruction overhead uses observed summary-input excess over preTokens;
unknown framing/changed behavior remains a limitation. Summary input reads the
warm preceding cache prefix and writes new context at the outside-main TTL.
A different summary cache cohort must write cold input. New summary text is
not assumed already cached on the first resume.

Actual resumed cache evidence takes precedence over gap-only expiry inference,
including possible same-directory warming. On an altered prefix, calibration
estimates the unchanged leading system/project footprint from post-compaction
reads, capped below summary output; observed reads can establish warmth for
that unchanged footprint. Other replacement context reuses only after a modeled
request has written/read it within its lifetime. Timing is estimated from the
trigger and outside-main TTL, never the applied boundary. Context reductions
and retained off-history carry through later requests, repricing context tiers
and later summary input until an observed compaction converges the paths.
Multipart/cohort changes or unexplained input decreases leave affected costs
unpriced. Each linked or unmatched observed summary is charged once.

Uncertain activations branch weighted context states, merging equal states after
replacement or convergence; the expected cost does not compact a fractional
number of tokens across price tiers. Final summaries receive their activation
weight with no return savings. Full on/off totals retain common unknown charges;
unchanged unknown components may cancel in the comparison only.

On and off, and every sensitivity run, are paired session by session, as the
cache TTL replay pairs parts. A session is unpriced when either run is, such as
for unknown eligibility, missing full-prefix calibration, or a window/TTL replay
that failed for that conversation. Sessions where idle compaction could act, those
with an eligible, unresolved or applied idle period, extrapolate the difference
to the unpriced sessions by their mean, with the same 95% margin as the TTL
replay; a session where it could not act changes nothing and counts exactly,
even when its replay failed, so its zero does not dilute the estimate.
`coverage` counts priced and total sessions, plus those T3 could not settle,
which are left out and stand in at the line's share; when any were left out,
keepalive does not compare against the idle alternative. The extra re-read break-even per
resumed summary divides the priced sessions' saving by their own resumed
summaries. The extrapolated delta decides whenever one session it could act
on was priced; with none, the check stays unknown. The keepalive comparison adds
the idle alternative's margin to its own. Closed/open,
maximum-summary and late-trigger scenarios explain uncertainty without vetoing
the aggregate point winner. When closed/open endpoints bracket a crossing,
a common uncertain activation fraction is replayed to find a break-even, including
sequential effects. No bracket is not proof that no internal crossing exists.
Extra re-read cost per expected resumed summary would erase on's saving; it is a
fixed-behavior caveat, not an unbounded recommendation input. Context-size totals
include summary-only final periods.

## Keepalive pings

`keepalive` replays each session sequentially for no pings and every candidate
cap. Pings fire every five sixths of the cache lifetime after a main request,
such as 50 minutes under a 1h TTL, below the estimated native idle-compaction trigger at
54 minutes, and 25 minutes under Codex's documented 30-minute minimum. Each ping
uses the preceding main request's pricing metadata, reads its accumulated context,
and adds a prompt and reply. Prompt size is the median growth between compatible
consecutive inputs minus the preceding reply, excluding compaction boundaries;
a cold rewrite is not new input. Reply size is the median recorded output. Both
prompt and reply remain in later context. Missing incremental geometry leaves
ping size unresolved. Recorded requests
use their own provider, model, tier, speed, geography and context size.
Measured reads remain warm for unchanged recorded context, even after a local
entry expires: another session may have warmed that prefix. Changed context uses
the sequential session-local cache model, without assuming unrelated activity
also warms the changed prefix.

The shared window replay applies the same recommended compaction controls used
by the idle check to every policy, including compactions caused by added ping
context and their summary costs. Cache warmth and added context travel through
later pings and requests. A compaction removes preceding ping context; pings
sent after it read or write its recorded post-context and remain in later turns.
Missing post-context leaves affected sessions unpriced. Recorded known idle
compactions are undone on both the no-ping and ping paths, which keep idle
compaction off. Only the linked compaction billing parts are removed; ordinary
messages and advisor work in the same request remain billed and messages still
update the conversation and ping schedule. Its own check supplies the competing on policy's saving at the
same recommended TTL and window. The two policies' savings are never added.

Caps include one ping and the counts that could rescue recorded returns, up to
the seven-day expiry of recurring Claude Code tasks
([scheduled tasks](https://code.claude.com/docs/en/scheduled-tasks), checked
2026-11-08). Without recorded client lifetimes, returning sessions are assumed
to stay open and awake. Each final period pings for the full cap, including
beyond the observation window. Details show every cap's cost and saving, the
same cap with final sessions closing immediately, and a break-even closure time
when that sensitivity can reverse a losing result. Added summaries triggered
by final pings are included in their cost and removed in the closed sensitivity.

Codex periods are priced only for models with billed 30-minute writes, whose
lifetime is documented and refreshed by reads
([OpenAI prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching),
checked 2026-11-08). Codex pings every 25 minutes whatever the write lifetime. Recorded uniform
12-hour writes keep their actual write rate and long coverage, and the ping
merely preserves that existing expiry.
Mixed write lifetimes leave prefix geometry unresolved. Older models' retention
is a range. Every cap compares the
same fully priced sessions, and every dollar figure is extrapolated from them to
the unresolved sessions by idle periods: the priced sessions' saving per period
times all periods, a ratio estimator whose 95% margin comes from how far each
priced session strays from that rate. It assumes the unresolved sessions
resemble the priced ones.

Current ping state is unknown: scheduled-task metadata does
not establish a task's purpose, and recorded turns remain ordinary activity.
There are no task-ID flags or text heuristics. Every result stays advisory and
never changes the exit code, including a priced recommendation for no pings.
Neither harness has a native mechanism for capped idle pings.

## Shared component measurements

`Scan.exposure` adds historical component revisions, request views, and invocation
evidence. Components retain Unicode
character counts, opaque identities and fingerprints, source locations, one
owner (`skills` or `context`), and a server/namespace attribution key, or a plugin key where the record explicitly
identifies it. A listed skill, a tool definition and a Codex namespace also
keep the first sentence of their description, at most 200 characters, which
the report shows as what the line does; no other text is kept. Listing entry spans are members of their aggregate;
member sizes must not be added to the aggregate. Listing replacement captures
backfill and description expansion as a new aggregate revision. It does not
assume removing one entry shrinks the next listing by that entry's size.

Codex full/delta `world_state` records supply rendered host skill listings,
namespace descriptions, instruction text, removals and opaque schema identities.
In a delta, an omitted `tools` or `top_level_tools` map keeps its recorded entries.
An explicit `null` clears that map, and a `null` entry removes only that entry.
Codex 0.180.0 nests `top_level_tools`: its `tools` entries are the same tools the flat
map names, while `exec` entries and the `exec_helpers` hash keep their path as their name.
Structured skill entries and policy flags retain unknown sizes. In particular,
`top_level_tools` hashes are never tokenized. `response_item` items of type
`additional_tools` supply actual provided schemas. Claude attachments supply
rendered listings, instruction files, prompt/tool snapshots, deferred-tool and
agent-listing deltas, surfaced schemas, and server instructions. Deferred schema
records are distinguished from exposed definitions. Unclassified rendered
attachments stay visible as context evidence with unknown category.

The revision count in **Component coverage** includes each distinct component
and listing member seen as confirmed or candidate context for a request in the
selected window. A revision already active at the start counts if it reaches a
request. A revision replaced before the first request and a tool definition
seen only in a local deferred catalog no longer count. An unreadable line can
still name a synced skill or auto-memory directory. For that check the scan
keeps names active at a selected request, including deferred aliases, and
names replaced since the preceding request. Names retired before an intervening
pre-window request no longer affect the recommendation.

Chronological attachments and world state give candidate context. Compaction
clears that state until new evidence arrives. Claude records wire exposure
through a request shape or full Messages API parameters. Its `base`/`keep`/`tail`
digest chains reconstruct message identities when the base is available.
Copies with different message digests leave exposure unknown even when the
shape and character count agree. A difference confined to local deferred
definitions leaves the request unchanged. Current settings and installed file
sizes do not establish historical exposure.

`Report.exposure` calibrates one pooled tokens-per-character ratio per cohort, only from linked,
measured, single-part, complete text-only inputs with a matching request/response
model, grouped by harness, model and provider. Claude requests that record a
shape and only known text message blobs are complete. A blob holding an image,
document or redacted thinking is not text and blocks calibration; a thinking
block's opaque `signature` is dropped and every other field, tool input
included, counts. It uses the observed input tokens per Unicode character
of serialized system/messages/tools, including framing. Transfer to component
text is an estimate. Recorded component token counts take precedence in the shared sizing
primitive. Without matching calibration, output keeps characters and unknown
tokens/dollars. Images, opaque blocks, deferred definitions, digest-only requests,
and multi-iteration totals cannot calibrate partial text.

`Report.context` prices each piece of recurring context. Claude requests
with a recorded `api-request-shape` or full parameters qualify: tool
definitions, then the system prompt, lead the prompt in recorded order. Codex
requests qualify through their candidate `world_state` and `additional_tools`
exposure; Codex records no prompt order, so every Codex piece is bounded by its
history alone, and with no calibration it uses
[OpenAI's rule of thumb](https://help.openai.com/en/articles/4936856) of 0.25
tokens per character. A Codex piece recorded only by identity, such as
metadata-only instructions or a `top_level_tools` hash, stays an unpriced row,
except that a provided schema of the same tool in the request measures it.
Prefix membership follows each request's own tool list, not where a component
was first seen. Attachments such as skill listings and instruction files ride in
messages at no recorded offset, so their history bounds them instead: a
revision the session's previous request carried lies between the end of the
system prompt and the end of that request's content, a new or changed revision was
appended after that request's input and its reply (output less reasoning, none
where reasoning is not counted apart, as for Claude), and
lies within this request's content, and with no usable previous request, or when the tools,
system prompt or model's tokenizer changed since it, it lies anywhere after the
system prompt. Claude Code marks the last message for caching, so a Claude
request's content ends at its cached reads plus writes; the ordinary input after
them is a few framing tokens. When the measured pieces do not fit there, or for
Codex, content runs to the end of the input. An attachment is priced only when every offset in its bounds
falls in the same cache slot; otherwise it stays unpriced for that request. A
row with any unpriced piece in a request, such as an MCP server whose tool is
priced but whose instructions are not, is unpriced for that request. Each piece's calibrated
tokens are charged at the slot they fall in: cached reads, then 1h writes, then
5m writes (for Codex, its recorded 30m or 12h writes), then ordinary input, at the request's model, provider and context
tier. A request whose calibrated pieces exceed its recorded input is left
unpriced rather than clipped. A piece's cost covers priced requests only; its
estimate scales that to every request that carried the piece and is unknown
when none could be priced, which the report shows as unknown, never $0. A piece repeated within one request counts
once. Skill listings split into their member skills plus the listing framing;
Codex rendered catalogs split into path-identified
skills and framing. Their aggregate revision still determines cache placement:
every share is priced only when the whole catalog fits one cache rate. The
shares conserve the aggregate's priced charge without charging it twice.
Each row scales only its own priced observations; estimates for changing
membership can have different coverage and must not be summed as a catalog
counterfactual.
MCP tools group by server. Each server also has `details`: `ContextKind::McpTool` rows
for individually recorded tool schemas and `ContextKind::McpDiscovery` rows for recorded
discovery text. Each schema occupies its input position once, while its charge
also credits the server total. Parent coverage remains unpriced for a request
with any opaque member even when some detail rows can be priced. Tool calls
credit both their server and their own schema row. Details and server totals
must not be added together. Each report row still shows its own full measured
saving, while aggregate totals identify a detail by its parent row and exclude
that detail's money, share and margin when the parent is also selected. The
detail change count stays visible. A discovery listing and a subsequently surfaced
schema remain distinct even when their names match. An OpenCode MCP skill detail
is nested under its server when the source and server switch are resolved, and
its cost and recorded calls credit that server even when a later permission
prevents a separate skill edit. Only a resolved detail inherits a server's
switch or managed `mcp.use` policy. After a server is turned off, its switch
still covers a skill when the request's Code Mode catalog recorded that server
namespace. Without a matching active declaration or this evidence, a namespaced
project skill keeps its own permission. Claude MCP skills have no
measured switch and remain standalone, so their costs stay out of the Claude MCP
server total. When a request also records the matching server, the skill's
observed calls and last use still credit that server's use count.
One-off attachments and skill bodies are excluded because no setting removes
them up front. Rows group by the settings files of the profiles that own each
request, so a request native Claude Code and a T3 instance share, or that T3
could not settle between instances of one home, lands on that file's row once.
`shares` breaks a row down by the profile sets that recorded its requests.
Recorded uses (tool calls, results and skill invocations) follow the owners of
each session that recorded them, or the profiles of its transcripts when that
session has no request, and count on every row that shares a settings file with
them. A request no selected profile owns, such as one of a T3 instance removed from
settings, has no setting to change and prices no row; it stays in the bill.

Tool results are `ContextKind::ToolOutput` rows, one per tool and one per MCP server. A
result stays in the conversation until it compacts: output the previous request
held is carried, and output beyond it is new, under the bounds above, except
that new output follows the previous request's input and its whole output rather
than its reply less reasoning: a result returns within its caller's turn, which
keeps the caller's reply, tool calls and reasoning, whereas a later turn may drop
reasoning ahead of an attachment. A result
that is not plain text, such as an image, leaves its row unpriced for that
request. The report counts results in the window and the characters of the
largest one. The report lists each beside the cap that limits it:
`bashOutputMaxChars` or `BASH_MAX_OUTPUT_LENGTH` for Claude's Bash (about 30,000
characters when unset), `MAX_MCP_OUTPUT_TOKENS` for Claude MCP servers (25,000
tokens when unset), and `tool_output_token_limit` for Codex.
Since [Claude Code 2.1.346](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21346),
background MCP results over 50,000 characters spill to disk unless the tool
raises `anthropic/maxResultSizeChars`. A completed task notification that links
an MCP call ID to an output file lets replay attribute a later `Read` of that
path in the same session to the tool and its server. Only the returned content
counts. Replay compares path digests, never opens the file and counts no extra
MCP call. Without that link the output stays with `Read`. No cap change is
recommended: a lower cap leaves the model to read the rest back, which
transcripts cannot price. Each context row carries its `harness`.

Each row names the setting that removes the piece: `enableArtifact` and
`enableWorkflows` for those tools, a bare-name `permissions.deny` rule for
other tools and `mcp__<server>` for a server, which
[remove the tool from context](https://code.claude.com/docs/en/permissions),
and `skillOverrides` set to `user-invocable-only` for a local or bundled skill.
Skills named `anthropic-skills:<name>`, synced from claude.ai, share one row
turned off by `syncClaudeAiSkills: false`; a typed or called short name counts
for it only while the active catalog lists no other skill by that name and
no [built-in command, bundled skill, or alias](https://code.claude.com/docs/en/commands)
reserves it, including commands unavailable in that session.
Every replacement rebuilds those aliases. Explicit typed-name evidence stays
separate from catalog membership. A namespaced skill can come from a plugin or
added directory, or it can be an MCP server skill named `<server>:<skill>`.
Claude attribution starts with the first request listing both the skill and its
server's tools or instructions. Later listings of that skill in the session
keep the attribution if the server disappears. Earlier listings, other skills
sharing the prefix and claude.ai synced skills gain no such attribution.
A matching plugin name in the profile's `enabledPlugins` entries keeps the
source unresolved, including under `--defaults`. A plugin's MCP server has
its own `plugin_<plugin>_<server>` namespace, so its skills can still be
attributed when the same request records that server. A change in attribution
does not move an unchanged listing out of the cached prefix.
If a call's session never lists the skill, it counts only when its name
identifies a single skill row.
The signed-in Claude Code 2.1.358 probe loaded a synthetic stdio MCP server and
confirmed its Skills-extension handshake in a stream init event. Claude Code's
`--print` mode does not load MCP skills, so it emitted no Skills-extension
listing to compare under `Skill(docs:deploy)`, `Skill(mcp__docs__*)` or
`mcp__docs`. The isolated interactive profile then stopped at first-run setup,
so no signed-in interactive listing evidence was established. Claude MCP skills
therefore keep today's unswitchable line with no control, verdict or saving.
Their measured context cost stays visible as a standalone row, while classified
skill calls still count as uses of the matching server. OpenCode MCP skills
retain the server-switch behavior described below.
For Codex, `mcp_servers.<id>.enabled = false`
in `config.toml` removes a server the request's own profile declares (a request
copied into several profiles gets one only when each declares it under the same id),
and `features.apps = false` removes ChatGPT apps (`codex_apps`); other Codex tools
have no switch. A named MCP tool has its own Claude deny rule or Codex
`mcp_servers.<id>.disabled_tools` entry when its server id is unambiguous in
every owning profile. Codex additionally requires a native completion whose raw
server/tool identity exactly matches the candidate control in each profile;
model-facing tool names may be sanitized or shortened, so unmatched names get
no per-tool patch or verdict. The Codex deny list applies after `enabled_tools`.
A recommendation to disable the server covers its individual tool changes,
so the changes do not add redundant per-tool edits.
Instruction files have no switch; Claude's MEMORY.md is auto memory, not an
instruction file (see [Auto memory](#auto-memory)). Core tools, the system prompt
and the listing framing are always
sent. Calls count `tool_use` IDs in the window once, even when copied into several
transcript files. A copy cannot say which profile made a call, so it counts for
every row of its tool that shares a profile with it; skill uses count only the
model's Skill calls, since a hidden skill can still be typed, except where the
switch removes the skill entirely, where typed requests count too. A piece still sent
today with a positive cost and no recorded use is recommended off (`Verdict::Off`,
exit 1), whatever the amount, when the first shaped request in the
window of one of its profiles already carried it and none of its profiles'
transcripts could hide a call to it. An unreadable line could if its bytes name the piece (see
below), or if its transcript has a tool result whose id matches no parsed call,
a sign that a record was cut off; so could a deferred line. One every profile
first sent later, one whose profile's transcripts could hide a call, or a Codex catalog
skill, whose uses are only partly recorded, gets `Verdict::Consider`, an advisory that exits
0, since the window cannot rule out a use. A used piece whose `estimated_usd`
divided by its uses (`cost_per_use_usd`) exceeds `Report.max_cost_per_use_usd` (default $1,
`--max-cost-per-use`) also gets `Verdict::Consider`; otherwise it is kept. The ratio
does not depend on the window's length. A piece with no priced request or
unresolved service-tier evidence gets no verdict. Duplicate Codex copies can
still receive a path-based recommendation without dollars. The cost is gross: removing a piece leaves later
cache writes, compaction timing and replacement work unmodeled, and rows are not
additive with the TTL or compaction checks.

Whether an unreadable line could hold a call is settled while reading, without
keeping its text. The reader decodes the line's JSON string escapes and keeps a
hash of each token of letters, digits, `_` and `-`, plus one for the MCP server
in each `mcp__server__tool` token and one for the `Artifact` family. A tool,
skill or MCP server is named when its tokens are all there, so `Agent` matches
`"name":"Agent"` and `\u0041gent` but not `Age`. Skill names match without
regard to case, as a skill call resolves them; tool names do not. A native Codex
completion names its MCP server as written (`t3-code`), so the `"server"` value
is also hashed under the sanitized name the row carries (`t3_code`). Across the
file, the reader also hashes every tool result id and call id in the parsed
records and the whole `tool_use_id`, `call_id` and, for an output with no
`call_id`, `id` values in unreadable lines; an id cut off inside its value is not
read. Results whose id matches no parsed call, anywhere in the file and not only
in the `--since` window, are `Unreadable.unmatched_results`. Claude pairs `tool_use` blocks
with `tool_use_id`; Codex pairs `*_call` and `*_call_output` response items by
`call_id`. The id evidence
cannot name the cut call's feature, so a file with unreadable lines and any
unmatched result holds back every never-used piece of the profiles it records.
A row covers the transcripts of every profile whose switches live in its
settings files, including one that recorded none of its requests.
A call that never ran leaves no result and is no use. The method accepts one
miss: a call cut off inside its name whose client died before writing its result
counts as unused, though it may have run.

Codex skill controls and behavior were verified on 2026-11-08 against the
[official skills documentation](https://learn.chatgpt.com/docs/build-skills) and
[typed invocation protocol](https://learn.chatgpt.com/docs/app-server#skills).
Each rendered `- name: description (file: ...)` span gets its own recurring
listing cost. Root alias declarations resolve the file to its absolute
`SKILL.md` without inspecting today's filesystem. An unresolved/conflicting
alias, dot segment, or repeated separator leaves the path and disable control
unknown. Symlink equivalence is not inferred. Windows separators and drive-letter
case are normalized without folding case-sensitive path components. Root declarations and
unparsed framing remain in the framing charge. Descriptions and bodies are
never retained. Different paths sharing a name remain separate rows; repeated
identical entries contribute all of their rendered characters to that path's
row, with requests counted once. Replacing aliases also changes member identity.

`ContextCost.skill` publishes the resolved path, requested and loaded evidence,
ambiguous requests, duplicate entry count, and preferred retained path.
`calls` counts distinct observed user turns per skill, coalescing requests and
loads in that turn so they cannot inflate the cost-per-use denominator.
Native user-message aliases establish inferred boundaries and reconcile with
recorded turn IDs before or after the message. Injected skill bodies, images,
and shell-command echoes do not establish user turns. Without a boundary, evidence is
conservatively grouped within its session. These are observed uses, not
successful executions. Only a successful single parsed file-read command confirms a
load; failed or compound commands do not. Typed `skill` input with an absolute
path identifies its copy when that path is known. A unique unresolved catalog
entry still receives requested-use evidence by name, without inventing a path
control from the typed input. Name-only requests resolve against the active catalog
only when every copy resolves to the same path. Without an active catalog, a
unique historical path can receive a name-only request. Multiple possible paths
are excluded from each copy's uses and disclosed as ambiguous. Alternate symlink
paths are not guessed equivalent. Successful skill invocation
remains unknown. Existing invocation IDs and content-occurrence aliases
deduplicate copied events; a typed skill and its text mention share a request
ID when the same message contains both. Unknown recording coverage and zero
observations never prove nonuse.

An absolute-path `[[skills.config]]` entry with `enabled = false` removes a
Codex skill entirely, including explicit invocation, so typed requests count.
Its control is `skills.config`, an entry containing `path` and `enabled`;
generated TOML appends array-of-table entries rather than replacing existing
controls. Last matching entries win;
restart Codex after changing config. `allow_implicit_invocation: false` changes
invocation policy and is not claimed to remove listing cost.

Duplicate detection is by exact name within the latest catalog for each owning
profile set, independent of pricing. Retain the identifiable path with the
most recorded observations, breaking ties in listing order, and recommend
disabling other paths even without prices. The preferred copy keeps its
cost-per-use verdict when prices and service-tier evidence permit one, so it
may be worth considering off when even that copy exceeds the threshold. Conditional prices
retain the skill's observed-use evidence and disable control while leaving its
cost-per-use verdict unresolved. Repeated discovery of the same path
cannot be removed with a path control while keeping that path enabled; remove
the redundant discovery source. For symlinked duplicates, remove the redundant
link at its source; transcripts do not establish filesystem equivalence.
Every current member still gets its cost and path control when known.

These are rendered listing charges, never promised net savings. Codex can
backfill omitted skills or expand descriptions after a removal. No separate
listing-budget warning, fixed-space savings estimate, or body-execution
success is inferred from catalog evidence.

### MCP exposure and instruction budgets

Controls checked against authoritative documentation on 2026-11-08:

- [Claude MCP loading](https://code.claude.com/docs/en/mcp#configure-tool-search):
  `ENABLE_TOOL_SEARCH` supports `true`, `false`, `auto`, and `auto:N`. Unset
  now defers tools by default on supported models. Opus 4, Sonnet 4, Haiku 4.5
  and later support search; Google Agent Platform requires generation 4.5 or
  later. Azure-hosted Foundry deployments reject it. Experimental-beta and
  HIPAA restrictions, a denied ToolSearch tool, and gateway capabilities can
  prevent deferral. Per-server `alwaysLoad=true` opts into upfront loading;
  `alwaysLoad=false` overrides tool-author upfront annotations on v2.1.287+.
  This belongs in the MCP configuration that declares the server, not in a
  settings.json `mcpServers` patch.
- [Codex exposure controls](https://learn.chatgpt.com/docs/config-file/config-reference):
  `mcp_servers.<id>.omit_tools_from` names `direct`, `deferred`, and `code_mode`.
  Omitting one surface neither blocks calls nor enables another surface.
  Blocking uses `disabled_tools`; no retired tool-search switch is recommended.
  App equivalents use `apps.<id>.omit_tools_from`, `.enabled`, and
  `.tools.<tool>.enabled`. The id is the opaque app id from
  [`app/installed`](https://learn.chatgpt.com/docs/app-server#apps-connectors),
  not a tool namespace or display name. The parsed transcripts do not establish
  that mapping, so per-app prices and patches stay unavailable.
- Recorded schema and discovery context are priced independently where
  possible. Missing discovery evidence is unknown, not free. ToolSearch's
  own schema and result context can appear in their existing tool/output rows,
  but search turns and returned definitions cannot be attributed completely
  per server. Neither upfront nor deferred loading gets invented net savings.
  A small server used on most turns can be cheaper upfront. These controls are
  guidance only and never enter the automatic settings patch.
- [Claude instruction guidance](https://code.claude.com/docs/en/memory#write-effective-instructions)
  targets under 200 lines per CLAUDE.md. A recorded CLAUDE.md or CLAUDE.local.md
reaching that length
  gets a `vibes` card naming it beside what each 100 of its lines cost, without
  judging quality. Path-scoped rules can narrow loading; imports still load
  together.
- [Codex instruction loading](https://learn.chatgpt.com/docs/agent-configuration/agents-md)
  caps the combined chain at `project_doc_max_bytes`, 32768 UTF-8 bytes by
  default. The report shows the selected profile value beside recorded rendered
  bytes, which can include headers and wrappers and cannot establish that the
  source chain exceeded its budget. Project/CLI overrides and original
  source-file sizes are unresolved: the recorded chain may already be
  truncated. It does not claim to locate unseen files or recover lost text.
  A recorded chain whose rendered bytes reach that budget gets a `vibes` card
  naming the file that sets it, or Codex's default, beside what each 100 of its
  lines cost; it says Codex may have cut the chain short, not that it did.

Instruction sizes retain only byte and line counts for the latest recorded
revision; no instruction content is retained. Skill-specific costs remain
owned by the skills catalog check.

Invocation evidence separates typed and mentioned skill requests, command
wrappers, unresolved references, Skill calls, identified SKILL.md reads, direct MCP calls, actual
`item_completed.McpToolCall` completions, resource/prompt calls, and weak script
references. Body/result text is sized transiently and discarded. A request for a
skill is not proof of successful execution. A textual mention or command wrapper
needs a known historical catalog entry to count as a skill request; otherwise it
remains a weak reference. Meta user-role attachments are excluded from mention
inference. Codex user aliases without a shared message identity are matched by
their corresponding equal-text occurrence. Observed nested completions establish
positive evidence, never complete nested visibility. Corrupt pre-window exposure metadata invalidates subsequent candidate state and
adds a coverage issue, preserving the reader's existing billing-window semantics.
Calibration
estimates outside the request's measured input support stay unpriced.

No supported client/version
currently guarantees complete typed-skill or nested-call visibility, so the
exposure scan never marks a component unused by itself. Context verdicts rest on
the calls each transcript records: Claude records every tool, MCP and Skill
call, subagents' included, so a piece carried from the window's start with none
is unused. Codex catalog skills and pieces first sent mid-window stay advisory
when unused. Verdicts change no local agent settings.

Record shapes were checked on 2026-11-07 using local structural metadata only;
no real transcript text was printed or copied into fixtures. Claude's existing
synthetic request tail was corrected to the verified digest-string shape. Full
wire parameters follow the public Messages API, and typed skill input follows
[Codex UserInput](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/user_input.rs).
Current provider guidance distinguishes skill discovery from body loading:
[Codex skills](https://learn.chatgpt.com/docs/build-skills),
[Claude skills](https://code.claude.com/docs/en/skills), and
[Claude deferred tools](https://code.claude.com/docs/en/mcp#scale-with-mcp-tool-search).
[OpenAI tool search](https://developers.openai.com/api/docs/guides/tools-tool-search)
documents provided tool definitions. All guidance was checked on 2026-11-07.

## Auto memory

`auto-memory` checks each line once, over the memory context its own
profiles' requests carried, even when the context row is shared with
profiles whose memory switch differs. It judges memory as the context check
judges a skill, counting each memory file read back or written as a use: on and
never used is a change (exit 1), above `--max-cost-per-use` per use an
advisory, and otherwise, or once it is off, keep. Loading the memory index into
every request is not a use. A total that leaves out what could not be priced,
Codex's extraction and consolidation or unpriced reads, can show neither that
memory was free nor that it stayed under the limit per use, so it gives no
verdict there, as does an unknown total, an unresolved switch, or a price that
depends on a service tier a request that carried or wrote memory did not
record. As for a skill, a
transcript line that could not be read, or was still being written, could hold a
read or write, so memory with none recorded is then only worth considering off.
The check
reports the total cost, the reads and writes, and the setting that turns it
off; its `savings_usd` is that total. Once memory is off, the line
still shows what it cost and how often it was used earlier in the window.
Requests that recorded no context keep the memory files they were measured to
read back, and are assumed to have loaded memory as often as those that did, so
the context memory loads is extrapolated to them at the recorded requests' mean,
with a `~` and a 95% margin. That margin adds the carrying requests' own, grown
with the extrapolation, to one for how the unrecorded requests may differ from
the recorded ones, in which an unpriced carrying request counts at the carriers'
mean and one that carried none at zero. When none of the reads on unrecorded
requests could be priced, the rest stands as a lower bound, shown as "at least"
and naming those reads. `coverage` counts the requests that recorded their
context. When no request recorded one, or none that carried memory was priced,
the cost is unknown rather than zero.

[Claude Code](https://code.claude.com/docs/en/memory#auto-memory) keeps auto
memory on unless `CLAUDE_CODE_DISABLE_AUTO_MEMORY` (shell or settings `env`) or
`autoMemoryEnabled: false` says otherwise. While it is on, the system prompt has
a `# Memory` section and the `instructions` attachment carries `MEMORY.md` as
type `AutoMem`. The section, from its heading to the next top-level heading, is
measured apart from the rest of the recorded system prompt and placed right
after it; `MEMORY.md` is placed like any other attachment. Both form the
`memory` context row. A request that loads `MEMORY.md` without such a section,
as subagents do, leaves any memory instructions elsewhere in its prompt
unmeasured, and the check says how many did. Today's setting decides whether
memory is on, as every other check reads today's settings. It is resolved at the
working directory of the profile's latest main-agent request, where the user
worked most recently, once T3 has attributed requests, so a T3 thread sharing
the history never decides it, nor does a request whose owner T3 can't settle;
without one, the user and managed files decide. Claude Code takes one managed
source, so a nonempty admin-console cache (`remote-settings.json` in the
profile's root) replaces the managed file, which then decides neither memory
nor the effort, advisor and allowlist read beside it; a cache that can't be
read leaves the managed file in place. A cache that sets `autoMemoryEnabled`
or `env.CLAUDE_CODE_DISABLE_AUTO_MEMORY` leaves memory unresolved, and one
that sets `model`, `effortLevel`, `maxEffortLevel`, `modelSettings`,
`env.ANTHROPIC_MODEL` or `env.CLAUDE_CODE_EFFORT_LEVEL` leaves the
main-session effort unresolved, since that policy outranks every file but the
cache may be stale. A cached `advisorModel` leaves the advisor in force
unknown, and a cached `model` or `env.ANTHROPIC_MODEL` leaves the main model an
advisor ranks against unknown, so the Advisor model card suggests none. A T3 instance's memory, read from its user and managed
files, follows the same rule. A request T3 left open between
the line's profiles and an owner off the line may have run under that owner's
switch, so the line's setting is unresolved and it gets no verdict. The project's
`.claude/settings.json` and `.claude/settings.local.json` count, so `off_file`
names the file that owns it. Claude
Code reads the setting when a session starts, so a session begun before a change
keeps the old value until it restarts. When main-agent sessions in that
directory disagree with the setting at their latest request with a recorded
shape, such as one that still carries the `# Memory` section after memory was
turned off, the check notes how many, without changing its verdict. The scan
cannot see an environment variable set only in the process that launched
Claude Code.

Uses are Read, Write, Edit and MultiEdit calls on files in a memory directory:
`<root>/projects/<project>/memory/` under the profile root or alias, or the
directory a loaded `MEMORY.md` came from, which `autoMemoryDirectory` can move.
Read results move from the Read tool's output row to the memory row. The input a
write sent, which the model generated, is estimated at the output price of the
request whose reply made the call, using that model's calibrated token ratio;
writes without one stay unpriced rather than zero.

[Codex](https://developers.openai.com/codex/memories) memories are off unless
`features.memories = true`, and stay off when both `memories.use_memories = false` (which
keeps them out of the prompt) and `memories.generate_memories = false` (which
stops new ones) are set. With each full context Codex 0.167.0 adds a developer message part
tagged `memories.instructions` holding `memory_summary.md`, split into several
parts when long, its first part starting `## Memory`. A full world
state leaves it in context. Compaction rebuilds it: the summary in the
`compacted` record's `replacement_history` takes its place, and without one it
is gone. The settings decide whether memory is on, resolved at the latest
main-agent request's directory among those T3 settled to the profile, so a newer
T3 thread sharing `~/.codex` never picks that directory; with no such request, the
user and system files decide. That includes the `.codex/config.toml` layers of
a trusted project. When something the scan cannot record could change that, the
state is unknown and the line is a yellow advisory that memories may be on,
naming why: a project layer that sets memories in a project whose trust is not
recorded, a named config profile (or legacy `profiles` entry) that sets
memories, a named profile's `project_root_markers` or `projects` that could
add or drop a `.codex/config.toml` above the session's directory, up to the
user's home (whose own `.codex` is the user layer), that sets
them, or a T3 instance whose launch arguments, secret environment values or
machine policy could override them (as for Claude Code's T3 instances). Its turn-off advice then also names each file that sets memories, since
the user setting alone would not override them. Fully resolved settings keep a
definite on or off. A session there that carried a summary at its latest
request while the settings turn memory off is noted, and requests that recorded no context are
extrapolated over, or leave the cost unknown, even with memories off now, since they may have run
while memories were on. A missing summary shows nothing, since it appears only once one has
been written. Uses are
the dedicated `memories` tools (`list`, `read` and `search` as reads,
`add_ad_hoc_note` as a write priced like a Claude write, falling back to the
4-characters-per-token rule of thumb without calibration) and shell reads under `<codex home>/memories/` or
`memories_v2/`. Dedicated tool output moves to the memory row; shell output
stays on the shell's row. Extraction and consolidation run as requests Codex
records only in telemetry, so their cost is not measured: wherever memories may
have run in the window (not definitely off, used or loaded, or with a
`memories` or `memories_v2` store under the Codex home, which Codex creates only
once it generates memories), the line says so and its total is a lower bound. No local session has
enabled Codex memories, so its tests use synthetic records derived from the
0.167.0 source.

## Background generation

`background-generation` checks one feature each: Claude `prompt-suggestions`,
`session-recaps`, `goal-check-ins` and `agent-progress-summaries`, and Codex
`auto-recaps`. Controls come
from user, shared project, local and managed Claude settings, in ascending
precedence, and the active profile's inherited environment. Shared settings are
read at the recorded session directory. On user-owned Unix git repositories,
the local file is read at the repository root, or the main checkout for a
worktree, with a legacy session-directory local file underneath it. Outside
these repositories, including a repository rooted at home and Windows,
the local file stays in the session directory. These paths also feed the shared
idle, speed, cache and compaction ownership resolver.

In terminal sessions, merged settings `env` entries replace inherited shell
values. Hosting environments can instead preserve their launch environment;
unrecorded launch overrides and historical files remain explicit uncertainty.
The background variables are feature toggles or limits that can load before
Claude's workspace trust prompt. `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION` and
`CLAUDE_CODE_ENABLE_AWAY_SUMMARY` override their settings when they hold a
boolean form. Suggestions are off without feature flags, unless the variable
turns them on. Feature flags are off on any cloud provider and with any
variable that turns off their fetch, read as the advisor card reads them (see
the [reference](reference.md#advisor-model)); a provider variable selects its
provider with any true value, and an empty one selects none. `CLAUDE_CODE_GOAL_CHECKIN_MINUTES` accepts plain whole minutes up
to 10,080; `0` turns check-ins off and anything else means the 30-minute default.
`CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES` turns progress summaries off when
it holds a true boolean form; a false or other value leaves them on.
Codex reads `tui.auto_recap`, default true, from system and user config, then
trusted project `.codex/config.toml` layers from root down to the recorded cwd.
Root discovery honors `project_root_markers`, including an empty list. Current
trust is read only from the explicit cwd or project-root trust entry; absent
trust never becomes trusted because a transcript exists. Untrusted projects
skip project layers. Named profiles that may change the control or root
discovery stay advisory when selection is not recorded; a known trusted project
recap override wins over named-profile recap values. A worktree's `.git` file is
a root marker, so discovery never walks into its parent checkout.

Each distinct control retains only its applicable main requests, working
directories, owner, disabling setting and pricing coverage. Missing or relative
working directories, unknown trust with project overrides and unresolved
selection have an unknown current value, unknown cost and no recommendation.
Current values model the selected history; they do not prove historical enablement.
Only allowlisted control metadata is retained, never other settings,
environment values or file contents.

Claude Code 2.1.319 sends suggestions and recaps as forks of the main
conversation with `skipTranscript` and `skipCacheWrite`, so no transcript records
them. Each is estimated at a recorded turn end: the last main-conversation
response before the next user prompt, or the session's last response. Only
interactive terminal turns count (`entrypoint` `cli`, `querySource`
absent or starting with `repl_main_thread`); SDK and desktop clients run suggestions only when
they ask for them, which transcripts do not record, so those turns are counted
in the uncertainty instead. A suggestion follows any turn after the session's first
response when its last response sent and wrote at most 10,000 uncached tokens,
the client's cold-cache cutoff. A recap follows a turn once the session has three
user turns and the next prompt came at least three minutes later. Each later
recap requires two new user turns after the preceding modeled recap. A final
turn is not counted, since nothing shows the terminal stayed open. Responses,
prompts and modeled recaps before the window establish eligibility and spacing;
only turns inside it are charged. Focus and the suggestion throttle after many
unused suggestions are not recorded and are assumed favorable to running.

A fork writes no cache. Its prefix is priced as a cache read only while live,
else as ordinary input. Cache age starts at the recorded request's start, so
streaming output and the three-minute recap delay can exhaust its lifetime.
The recorded write lifetime takes precedence over the profile's current TTL,
with five minutes as the default. Its new input is the last response's uncached
input and output plus the instruction (about 350 tokens for a suggestion, 100
for a recap), and its output is assumed to be 50 or 100 tokens. Each feature's
comparison keeps the other feature's current state. A suggestion that reads a
live prefix refreshes it at response completion, which can keep a later recap
warm. A recap that reads a live prefix refreshes it at the recap's start. When
turning a feature off expires the prefix before the other feature or the next
recorded request reads it, the extra ordinary recap input or cache rewrite is
subtracted from the saving as `lost_warming`. Only reads
on the same model, speed and provider count, up to the prefix the recap read. Turns without
recorded usage are scaled from the priced ones, and with none priced the check
is unknown.

Uses (an accepted suggestion, a read recap) are not recorded, so nonuse is never
proven and the check never recommends a change: a feature that cost more than
`--max-cost-per-use` over the window is worth considering off (`Action::Advisory`,
exit 0), and one that cost less is kept, since it cannot have cost
more than that per use. Goal check-ins start ordinary-looking task
notification turns and Codex does not record automatic recaps, so both report an
unknown cost and stay advisory.

Subagent progress summaries are forks with `skipTranscript` too, one per running
subagent's changed transcript every 30 seconds or so; since 2.1.327 they are
written from short notes, on the small fast model for the Anthropic API from
2.1.328, so neither their count nor their size follows from what transcripts
record. A line whose window holds no subagent or unattributed request in its
directories, nor a subagent launched from one of its sessions (such as one in an
isolated worktree), wrote none, so it is measured at nothing and kept. Any such request
leaves the cost unknown and the line advisory, whichever client ran it: forks
are summarized in every mode, and other subagents in interactive terminals.
Claude Code honors the switch from 2.1.318; when the switch is set and an
install that reads the profile is older, or its version is unrecorded, the line
counts summaries as on and names the upgrade, or, when an upgrade can't reach
that install (such as a client that pins its own Claude Code), names that client
and suggests no switch. The `Subagent models` line
prices recorded subagent requests only, so it never includes summaries.
Sources: [the 2.1.323 notes](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21323)
and [the upstream report](https://github.com/anthropics/claude-code/issues/86879),
checked 2026-12-08. Each line names where to turn the feature off:
the settings file that owns the effective value, managed settings included, or
the environment variable that forces it. Every other check's recorded baseline omits
these unlogged requests and their cache refreshes. Sources:
[background token usage](https://code.claude.com/docs/en/costs#background-token-usage),
[prompt suggestions and session recap](https://code.claude.com/docs/en/interactive-mode),
[environment variables](https://code.claude.com/docs/en/env-vars) and
[Codex configuration](https://learn.chatgpt.com/docs/config-file/config-reference),
checked 2026-11-08.

## Speed controls and premiums

`Report.checks` includes the `CheckResult::Speed` variant, using the same report, rendering,
evidence, action and exit policy as the other checks. Its `current` and
`recommended` values describe speed after known disabling controls;
`replacement` names the owning setting syntax. `SpeedCheck.observed.premium` is the selected
window's rate-only premium at present API rates, with known subtotal and unknown
total kept separate. `current_estimate.premium` applies the current effective
speed preference to those tokens. Only the latter supplies this check's
`savings_usd`, and decides it: above zero, standard speed is an advisory, since
the speed the premium buys is not valued; zero keeps the setting; unknown gives
no verdict. It is a rate-only comparison, not net of cache switching. A
standard current preference keeps, regardless of old premium usage. No records
means unknown dollars, not zero.

Claude's default is off; per-session opt-in suppresses a saved true preference
at startup. Managed false, environment disable, unsupported selected models and
project/local overrides take precedence. When a saved premium preference would
otherwise be active, a Claude cloud provider or custom `ANTHROPIC_BASE_URL`, or
a Codex `model_provider` other than `openai`, leaves the current speed
unresolved, with no verdict. Only active-profile shell environment
is applied. The tool observes local files, not live session toggles, CLI
`--settings`, server policy or availability checks. Codex gates default on in
current documented versions; fast/priority and ultrafast use independent gates.
Its local system/user files and requirements are inspected. Premium support
uses the saved new-thread model before the top-level model. A project setting
either model can make support uncertain. Legacy
`profile`/`profiles` configuration is version-dependent (removed in 0.134.0);
new `NAME.config.toml` files require an unobserved `--profile` selection. Those
scopes and project trust/launch selection stay advisory when unresolved.

Requested controls have their own `Request.requested_speed` metadata and never
populate billed `BillingPart.tier`/`speed`. In particular the native
[Codex TokenUsageRecord schema](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/protocol.rs)
contains no billed tier. Native Codex historical premiums therefore remain
unknown; current-setting estimates can still use the recorded counts. Claude
response `usage.speed` and `usage.service_tier` identify observed rates, including
standard fallback after a fast request. Missing speed is unknown for this check,
even where the general historical cost estimate labels a standard-speed
assumption. Each sampling iteration keeps its own model and billing metadata.

The [OpenAI API price table](https://developers.openai.com/api/docs/pricing),
checked 2026-11-07, gives fast rates at 2x standard for the GPT-6, GPT-6.1 and GPT-5.6 models
`premium_multiplier` lists,
and GPT-5.5 at 2.5x and GPT-5.4 at 2x, each only at or below 272K input; ultrafast
is 6x across context tiers on the models it lists for it. `premium_multiplier` in `src/prices.rs` lists the
verified models. For `gpt-6.2-sol` and `gpt-6.2-astra`, checked 2026-11-27, fast is 2x at
every context size and ultrafast is 3x through 2027-02-28 and 6x from 2027-03-01
(Pacific time), so the ultrafast multiplier follows the time priced: a request's own for its recorded premium and a replayed compaction summary's, and the report's date for the current-setting estimate. For `gpt-6.3-astra`, checked 2026-12-11, fast is 2x at every context size and ultrafast is unsupported. Older or
unsupported combinations remain unknown. These API rates can differ from
a ChatGPT plan's multipliers, Fast at 2x on GPT-6.2 and GPT-6.3 Astra or 2.5x on GPT-6 and GPT-6.1 against included usage (2x on credits), and Ultrafast at 6x on GPT-6.2 or 8x on GPT-6 and GPT-6.1 against included usage (3x through 2027-02-28 then 6x on credits for GPT-6.2, and 6x for earlier models)
([Codex pricing](https://learn.chatgpt.com/docs/pricing), checked 2026-12-11),
which the report states beside the priced API premium. The existing same-model
pricing path preserves
reads, writes, write lifetimes, context tiers and Claude geography, with unchanged
server fees excluded from the difference. Unverified usage and missing prices
cannot supply a complete premium. Claude's fast and standard caches are separate;
recorded cache categories are held constant and cold-cache switching costs are
excluded. Monthly amounts extrapolate the selected window, independently of
other checks, with fixed work and no valuation of latency.

Current primary guidance: [Claude fast mode](https://code.claude.com/docs/en/fast-mode)
and [Claude settings](https://code.claude.com/docs/en/settings-reference#fastmode),
checked 2026-12-24; [Codex speed](https://learn.chatgpt.com/docs/agent-configuration/speed),
[Codex configuration](https://learn.chatgpt.com/docs/config-file/config-reference),
[profile migration](https://learn.chatgpt.com/docs/config-file/config-advanced#profiles),
[API fast mode](https://developers.openai.com/api/docs/guides/fast-mode) and
[API ultrafast](https://developers.openai.com/api/docs/guides/ultrafast-mode),
checked 2026-11-07. Synthetic metadata follows these schemas; no real session
content is stored or tested.

## OpenCode

OpenCode keeps every session in one SQLite database, which the reader opens as
T3's adapter opens `statev2.sqlite`: read-only, `query_only`,
`trusted_schema=OFF`, in one read transaction, never copying a live WAL file.
SQL extracts only counts, times, model and provider IDs, tool names and skill
IDs from each step; prompt, reasoning, reply and tool text never leave
SQLite. OpenCode 2's `session_message` assistant rows and OpenCode 1's `part`
`step-finish` rows are each one request. A session OpenCode 2 imported into
its own tables is read only from them, so a database both versions wrote
counts each step once. A step without recorded usage, such as one still
running or one that failed before its first token, is no request. OpenCode's
input count leaves out cache reads and writes and its output count leaves out
reasoning, so both are added back to match the other harnesses' usage.

OpenCode 2.4.4 and later store a step's input and cache counts at the size of
the final attempt's context, which the provider reports apart from what it
billed, rather than as billed; its output and reasoning stay billed
([anomalyco/opencode#67833](https://github.com/anomalyco/opencode/pull/67833)).
Two routes report such a size: Anthropic Messages, where a refusal fallback
bills the declined attempt too, and Google Interactions, where server-side
continuation bills the prompt again. A step records neither its route nor
whether either happened, and no billed breakdown survives, so a step started
from 2026-12-02T19:49:12Z, when that change merged, on a Claude or Gemini
model, which OpenCode's own gateway can route to either, on `anthropic` or
`google-vertex-anthropic`, or on `google`, `google-vertex` or `google-ai-plan`,
which can route to Interactions, keeps its counts only as how
much of the window it filled. Its input, cache reads and cache writes are left
unpriced, so it prices only its output, or nothing on a model priced by
context tier, whose tier the unknown billed prompt picks, and lines that price
it extrapolate over it. This holds for a step from an older version too, since
nothing in the database says which version wrote it. A session records only the version that created it, and a later one
may resume it, so the step's own start decides, whichever version created its
session; one started earlier came from a version that recorded billed counts.
Steps read from OpenCode 1's own tables are always billed. The window a step filled still bounds
the system prompt below.

OpenCode keeps only each session's latest instructions, skill listing and Code
Mode catalog (`instruction_state`), not what each request carried, so every
request of a session is taken to have carried them, at the start of its
messages, after the system prompt. They are sized at a quarter token per
character, as Codex's are. The system prompt's length is not recorded, but it
and those pieces fit in the smallest window the session's requests filled, so a piece is priced only
when every start that bound allows pays one rate, and is otherwise unpriced
and extrapolated over. A session OpenCode 1 wrote, or one OpenCode 2 recorded no
instruction state for, prices no pieces; its requests still count. A Code
Mode namespace is OpenCode's own when it is `automation`, `browser`, `machine` or `opencode`, and gets a
tool line with no switch; any other is an MCP server's, with T3 Code's
`t3-code-` and an ID named `t3-code`. A direct tool named `<server>_<tool>`
is credited to the one switched-on server, global or from the session's own
project, whose name it starts with; a project's declaration replaces a global
one of the same name, and a name two such servers could own credits neither. A session whose database rows OpenCode 2
has only partly migrated is read from both session tables, OpenCode 2's row
winning for a session in both.

OpenCode 2 records a compaction as a message of its own, holding the summary
request's usage and model; each one with recorded usage is a request, priced
like a step. One still running has none yet.

A request OpenCode sent straight to Anthropic replays its cache TTL through the
same cache chain as Claude Code's, with every agent's requests on one line,
since OpenCode sends one lifetime per provider. OpenCode records one write
count without its lifetime, so each replay writes every request at the
lifetime it compares, and the current setting is applied to the whole history.
A compaction, whichever provider wrote its summary, starts the session's
conversation over, so no later request reads what was cached before it.
OpenCode lists a fast mode as a model of its own, so its unrecorded speed is
taken as standard and the model ID keeps cohorts apart.

OpenCode's compaction and warming are not replayed, and its requests are left
out of the transcript audit, so those checks make no claim about an OpenCode
profile. Its spend still counts in every total, and its skills, MCP servers and
instruction files get their measured lines.

## Antigravity

Antigravity keeps one JSONL transcript per conversation. Each line is parsed
into the step's type, index, time, model and three counts, `input_tokens`,
`cache_read_tokens` and `output_tokens`, and its tool calls' names with the
Markdown file a `read_file` call names; its content, thinking and other tool
arguments are skipped unread. A step with any count is one request, and a
`CHECKPOINT` step, which summarizes the conversation, is a compaction request.
Antigravity ends every line it finishes with a newline. A last line without one
that doesn't parse is still being written: it is left unread, as Claude Code's
unfinished last line is. A finished line that doesn't parse, such as a fragment
a crash left, is skipped, as Claude Code's and Codex's unreadable lines are.
Either marks its conversation's `sessions` row incomplete. A last line without
a newline that does parse, as in a copied transcript, is read.
`conversation_summaries.db` is opened the way OpenCode's database is, and only conversation IDs, workspace URIs, agent names
and parent IDs leave SQLite.

`input_tokens` counts only uncached input: across 1,662 consecutive request
pairs on the maintainer's host (2026-11-27), 931 read exactly the previous
request's input plus cache reads, plus one, from the cache, and none read
more, so `cache_read_tokens` is added back to match the other harnesses'
usage. Without `cache_read_tokens` the request keeps its output, but total
input and cache cost stay unknown. A malformed tool list or argument leaves
the step's usage intact. `output_tokens` already counts thinking: it exceeds the visible reply
and tool calls on every request, and for all 100 requests of one conversation,
Antigravity's own per-request metadata (`gen_metadata` in the conversation's
database) splits it into reply and thinking tokens that sum to it. Gemini's implicit
cache bills reads at the catalog's cache-read rate and charges nothing to
write, so a Gemini request records zero writes.

Antigravity also offers Claude and GPT-OSS models, which Google Cloud serves,
so they are priced at models.dev's `google-vertex` catalog (see
[Prices](reference.md#prices)). Google Cloud's
[partner model prices](https://cloud.google.com/model-garden/partner-models/pricing),
checked 2026-11-29, bill Claude's cache writes at 1.25 times input for the
5-minute cache and twice input for the 1-hour one, and list input and output
prices but no cache-hit price for GPT-OSS 120B (unlike GPT-OSS 20B). Antigravity
records cache reads on GPT-OSS requests, about 3,000 tokens a request on the
maintainer's host, so they are kept as recorded and priced at the input rate,
and the price names that assumption.

Antigravity records no write count for Claude. A one-line
`agy -p --model claude-sonnet-5-5-low` conversation on the maintainer's host
(2026-11-29) recorded 11,230 input and 8,581 cache-read tokens on its first
request, and its next request read 10,951 more tokens from the cache than the
first had: the writes hide in `input_tokens`. A Claude request's uncached
input is therefore priced as 5-minute cache writes, though `sessions` exports it as the uncached input it was recorded as. Which cache
lifetime Antigravity asks for is not recorded, so this is an upper bound only
for the 5-minute cache, since some input may never be written; a 1-hour write
would cost 2 times input instead of 1.25. The request names that assumption.
Antigravity's subagent cheapest-model comparison uses the `google` catalog's
cheapest model Antigravity offers (see [Subagent models](#subagent-models)),
since both catalogs list models Antigravity can't run, and prices a Claude or
GPT-OSS request's recorded tokens there as Gemini's, its uncached input as
ordinary input.

A step that records no model is priced at the conversation's model only when
that model is a Gemini one, it read the conversation's cache, and every
earlier request in the conversation ran one model, by its record or by this
same rule, with no skipped line among them: Gemini keeps an implicit cache per
model, so only that model could serve the read, and a skipped line may have
held a request on another. A Claude conversation's first request already
reads a cache other conversations filled, so a read there proves no model. On the maintainer's host every `CHECKPOINT` records no
model and reads hundreds of thousands of cached tokens, so this prices them;
any other such step stays unpriced and is extrapolated over.

Antigravity records neither its system prompt nor the tools, skills and rules it
sent, so no piece of its context is priced. Its MCP servers, skills and rule
files each get a line of recorded uses instead, its cost unmeasured, and a
plugin is counted by the servers, skills and rules it bundles. Each step's
`tool_calls` give only their names, and a `read_file` call its `Path`, which
Antigravity records as JSON text and which is kept only when it names a
Markdown file. A call named `mcp_<server>_<tool>` is credited to the one server
whose name it starts with unless that server's cached tools exclude it.
When two could own it, such as `a` and `a_b` for
`mcp_a_b_x`, it goes to the one whose cached tools include it, else to
neither. A server turned off still competes for its tools' names, so its calls
aren't credited to another, though they credit nothing; one setting turning a
server off while another turns it on leaves it on. A read of a `SKILL.md` credits the skill found at that path, or, for
any other path in a project's `.agents/skills`, or `.agent`'s, `_agents`' or `_agent`'s, such as one in a workspace that
no longer exists, the skill it is. A skill is named as `agy`'s `/skills` names
it: by its `SKILL.md` frontmatter's `name`, else by its directory, which is also
the name of a read whose file is gone.

When `skills.json` names a package directory, directly or through
`include_only`, token-max models the selector introduced in `agy` 1.5.21.
A direct `SKILL.md` takes precedence. A directory with both version and
ordinary skill children uses ordinary skill discovery. For a versioned package,
`channels.json` can map `"stable"` to a version directory with a
`SKILL.md`. Without a valid mapping, the highest version with a `SKILL.md`
loads. agy compares the numeric components of the directory names and
accepts short versions, a `v` prefix and prereleases. A manifest can still
name an individual version directory or a direct skill in a directory
named `stable`. Excluding the selected version leaves the package unlisted.
Automatic skill folders still scan their immediate children for direct skills.

The chosen package version's `SKILL.md` is listed beside its manifest in `--details`. A
recorded read of another version under the same package credits the chosen
skill, even if the earlier file is gone. Only the chosen file supplies the
skill's name and whether it is offered to the model.

A recorded read of a skill outside the inventory leaves its place in the
model's list unverified. One skill in many workspaces is one line, and the
built-in `native_swarm` is `swarm`. A skill with
`disable-model-invocation: true` stays off the model's list and loads only when
the user types its `/name`, so its line says so; whether such a load leaves a
`read_file` call is unconfirmed. `disable-slash-command: true` hides a skill
from `/skills` and `/name` only, so the model is still offered it and it keeps
an ordinary line. `agy` 1.5.20 mounts some built-in skills, such as
`generative_ui`, only under server-side experiments that leave no trace on
disk (its prompt templates test `BuiltinSkillMounted`), and its `/skills`
omitted `generative_ui`, `mcp-app-development`, `permissioned-github` and
`plugin` on a maintainer host, so a built-in skill's line may name one the
model is not offered. `/context` lists no skills before a conversation's first
generation.

A rule file's uses follow its frontmatter `trigger`, which `agy plugin
validate` (1.5.17) accepts as `always_on`, `model_decision`, `glob` or
`manual`; it says a file with none of them never applies, and `GEMINI.md` and
`AGENTS.md` take no frontmatter and are always on. An `always_on` rule is in
every turn, so it counts each window conversation whose workspace it applies
to, taken from `conversation_summaries.db`; a workspace that no longer exists
has no rule files to find. agy's built-in customization guide says a
`model_decision` rule, like a skill, is listed by name and description and
loaded only when the model chooses it, so its uses are `read_file` calls on
it, as a skill's are on its `SKILL.md`. A `glob` rule loads when a matching file
is in play and a `manual` one when the user mentions it, and neither leaves a
record beyond the prompt, which is not kept, so their uses are unrecorded
rather than counted as none. A scratch `agy` 1.5.17 conversation with one rule
per trigger bore this out: the model's first step read the `model_decision`
rule with `read_file`, reading a file the `glob` rule matched left no step or
call naming the rule, and an `@[name](file://…)` mention of the `manual` rule
appeared only in the user's own prompt text, which token-max never reads. A
`read_file` call on a `glob` or `manual` rule, as when the model finds it by
listing the workspace, is not a load and isn't counted.

Which files and fields load follows `agy plugin validate` on synthetic plugins
(1.5.17): a manifest's directory entry loads the items directly inside it, or
the entry itself when it is one item, and `include_only` and `exclude` name
items literally, not as patterns. An Agent Plugins plugin loads its servers
from `mcp.json` and ignores its root `mcp_config.json`, and a server its
`com.google.antigravity/mcp_config.json` declares that `mcp.json` doesn't is
ignored. A server's `tools` maps each tool's name to its settings, so
`tools.<tool>.eager` marks one tool eager; `agy mcp disable` writes
`"disabled": true` on the server. An agent is a Markdown file in an `agents/`
folder or a directory holding its `AGENT.md`, and one whose frontmatter names
none is skipped. Gemini's implicit cache has no setting, and Google keeps a
prefix only best-effort, up to 24 hours in memory (and on Gemini 4 up to 12
hours on disk), with no guaranteed retention
([implicit caching](https://aistudio.google.com/docs/caching#implicit-caching),
checked 2026-12-07), so no cache check replays an Antigravity profile.

Its compaction threshold, `AGY_CLI_AUTO_COMPACT_OVERRIDE`, is replayed as
[compaction windows](#compaction-windows) are. Each `CHECKPOINT` step is a
compaction event on its own request, sized by that request's input, and with
the request after it is a calibration sample: summary output and resumed
prefix. Transcripts record whole seconds, so the checkpoint's step orders it
among requests of its second, both for the sample and where the replay resets. Antigravity's normalized input
already counts cache reads, so the prefix is the resumed request's input, as
for Codex. A Gemini request records no cache writes, so a shorter prefix writes
nothing; a Claude request records
none either, so its unknown writes leave its session unpriced under the
candidate. Before 1.5.15 the variable applied to only some models.
Transcripts record no agy version, but each run's log in
the profile's `log/`, a CLI's `cli-<start>.log` or an ACP server's
`acp-server-<start>-<pid>.log`, records the language server's version. The newest run, the one whose
log's start is latest, is the agy that will read the variable. Only a report
reads the logs; the `sessions` export reads none. A percentage
resolves against the catalog's context window for the model across every
provider that priced its requests; providers that disagree, or none, leave it
unresolved. A line whose history's models, before the window too, resolve it to
different windows, or only some of them, shows no current window and is
unpriced, since replacing it would move each one's threshold.

Gemini's implicit cache guarantees no lifetime, so a modeled compaction's
cache is priced from the checkpoints the profile recorded. Every recorded
first request after a checkpoint read its prefix uncached, so the first
request after a modeled compaction does too. For each model, the longest gap
after which a conversation's very next request, on the same model, provider and
agent with no checkpoint between them in step order, read that fresh
prefix back from the cache bounds how long a recorded hit on that model carries
over to the shorter prefix: a later request on it within that gap of its
conversation's previous one keeps its recorded hit, never reading more than
the request recorded, since an implicit cache may match only part of a prefix.
Any other recorded hit, such as one after a longer idle gap, on a model with
no such evidence, or on a prefix another conversation warmed, is uncertain.
Each window is priced twice: once with the current window keeping every
uncertain hit and the candidate losing it, which saves least, and once the
reverse, which saves most. A window gets a price only where both runs are
priced and agree on whether it saves, taking the smaller saving; otherwise the
comparison is unpriced and says why. A request that reaches either window, even
one whose pass goes unmodeled, counts toward the version check.

## SSH hosts

`--ssh HOST` runs `ssh -T -x -a` in batch mode, without forwarding, local
commands, a configured remote command or a persisted control master, with
stdin kept open (OpenSSH 8.7 or newer for those overrides), and asks
the destination's `sh` to run `token-max doctor --ssh-scan`, or
`token-max sessions --ssh-scan` for session lines or `token-max audit --ssh-scan`
for an audit, with this build on Linux or
macOS, x86_64 or arm64. The script first prints one short line:
`run` before it execs what it found, or `copy`, `nocrabx` or `none` when
it found nothing to run, after a `skipped <build> <what it ran>` line for each
stand-in that did not match and a `rejected` line when the coordinator's copy is
cached there but does not run. A separate `ssh` call streams a copy of this
binary, which is cached by an atomic rename once its SHA-256 matches, and then
run with `--version`, exiting 4 if it does not run. A copy that does not run
stays cached, so it is not sent again, and the script runs `--version` on a
cached copy every time, so a cache shared between systems, or an upgrade there,
decides by what runs where it is used. A `token-max` that is the same file as a
`crabx` the search found is crabx's launcher and is not run directly. The cache
names a copy by the first 16 hex digits of its SHA-256. On the coordinator's
platform the exact copy takes precedence. Where no copy runs, or on another platform,
the script looks for an installed `token-max` that is this build, then runs
`crabx --require-attestation token-max@<version>`, then `npx -y @kixel/crabx
--require-attestation token-max@<version>`, which fetch this version's release
into their own cache, refusing one without a verified attestation. `nocrabx`
means neither is there, and `none` that one was and neither fetched this build; a
terminal run of `doctor` or `vibes` then asks whether to install crabx there, and
every other run fails naming the commands. All
stand-ins must print this build's analyzer fingerprint with `--ssh-build`. The
fingerprint covers the sources, manifest and lockfile. When there is no match,
the error names the skipped candidates and gives a way to use this build.
The stream's header still rejects one of another build. The destination's own discovery, frozen
snapshots, readers, exposure extraction and checks produce the same report a
local run there would, priced from the catalog the coordinator sends and dated
by the destination's own clock once its scan ends. Its stderr is discarded, so
login-script output cannot reach the report; failures come from the stream or
from the exit status of `ssh` (255), the platform check or the copy and
crabx install steps.

The stream is private to one build. The destination writes a header naming the
package version and a fingerprint of the stream's types. For `sessions` and
`audit` it then starts scanning; for `doctor` and `vibes` it first lists its
Claude profiles whose unset main TTL defaults by how they pay, and scans once
the coordinator sends back how each pays; an answer for a profile it didn't
list fails the run.
The coordinator loads prices meanwhile and writes one request on the
destination's stdin: the price catalog and the job. For `doctor` and `vibes`
the job is a report, which says whether to answer with `vibes`' cards instead,
with `--max-cost-per-use` and the report format (this terminal's
width, color and Unicode settings, `--details` and the host's label); for
`sessions` it is the session export; for `audit` it is the audit, with the
repository's remotes and the list limit. The destination then writes its printed
report and whether it recommends a change, its session lines, or its ranked
findings, each with its window, or a failure category, then ends the stream.
An audit with a ranked list longer than the limit fails the run. Each host
sends every tool's total, since totals add across hosts, and the coordinator
cuts them to the limit only after merging.

When `doctor` walks on a terminal, the job says so and the stream stays open.
The destination checks its changes against its own files, as a local walk
does, and sends them with its report: each change and the target index it
edits, the MCP entries it may remove, its steps by hand, each target's file
name, its home and its spend every 30 days. It keeps every file's text as it
read it. The coordinator asks the questions and sends back the answers, each by
its index among the destination's offers, never an edit or a path. The
destination replays them, rejecting an index it never offered, and replies with
its report marked with the answers and the masked diff of each file it would
write. After the confirm, the coordinator sends the write; the destination
writes its files as a local write does, finishing even if its stdin closes
meanwhile, and replies with each file written, or a failure category with the
files it wrote before failing. It then keeps
reading: when `doctor` hands off to `vibes`, the coordinator asks for its
cards, which the destination sends with their changes checked against its
files as they are now, and the review, confirm and write repeat for them. Off
a terminal a destination sends its cards with their conflicts already
resolved, since only it can tell which of its files a symlink makes one. The
coordinator tells a destination that wrote that the audit is done, and the
destination exits 0 without another message. A coordinator that never asked
for a write closes the connection, and the destination exits without
writing. Remote reports, diffs and file names are
printed with terminal controls escaped as reports are. Any other build, a
truncated or trailing value, a result for another window or job than
requested, or a nonzero exit fails the run. The coordinator sets each session
line's `host` and orders every host's lines by first request. The coordinator
prints a destination's report text with every terminal control escaped except
line breaks and, when color is on, the color sequences reports use, and writes
every session line string with terminal controls escaped as JSON `\uXXXX`.

The scan never leaves its host, so the coordinator holds at most its own scan
however many hosts it audits, and each destination's memory is that of a local
run there.

Every host is analyzed separately against one price catalog, so cache replay,
profile ownership, coverage and settings never mix between hosts, and paths
keep each host's meaning. A history copied between hosts is billed in each
host's report, and the one total that heads a run of several hosts adds their
figures as they are, so it counts that history on each. Each host sends beside
its report only its own sums, never its scan. The first failure, of a host or of loading
prices, stops the run at once: every `ssh` process is killed and reaped, and a
destination stops when its stdin closes. SIGINT and SIGTERM, or Ctrl-C and Ctrl-Break on Windows, do the same
before exiting 2. Each `ssh` client runs in its own process group, on Windows as
well, so the terminal's Ctrl-C reaches only the coordinator,
which stops the clients itself. After a walk's confirm, a signal closes every
remaining SSH session. Only the destination that was already sent the write can
still change its files: a write it started finishes though its stdin closed. The others exit without writing. A write already under way on
this host finishes, and no later host's write starts.
A signal at `vibes`' offer or questions after `doctor` wrote exits 2 like any
cancelled question, saying no further settings were changed: every write was
reported before the offer, so what was written stands, and a destination
stopped there is not asked to end its audit.

## Session ownership

Claude Code rewrites `sessionId` on copied records. Their
`forkedFrom.sessionId` names the immediate source, which can itself have
copied the request. For each request ID, only an occurrence without that
marker can own the charge. If several sessions qualify, the shallowest
recorded fork chain wins, then the earliest first record, then native ID.
A shared start time alone never combines requests.

With only marked copies left, `sessions` exports no charge or synthetic
source row. The host report still counts the deduplicated request once.
A fork's `start` is its first owned request in the window. Its branch spans
can include earlier copied records.

## Transcript audit

`token-max audit` replays each session's requests in time order and compares
each with the one before it. It reads every record of each transcript the
window reaches, so the window's first request is compared with the one before
it however old, as when a session is resumed the next morning, and the tool
calls and compactions between them count too; findings and totals count only
requests and tool results in the window. A record before the window that cannot
be read, such as one with a malformed usage counter, does not fail the audit, as
it would in the window: it leaves the next request uncompared, since what that
record cached is unknown. A Codex fork begins with copies of its source's
records, which it replays, so its own first request is compared with the last
copy; each copy, and each tool result and compaction in it, is billed and
counted once, in the source session, as in the session export.

**Lost cache reuse.** A request lost reuse when it read less of the cache than
its predecessor left there. For Claude Code that is the predecessor's cached
prompt, its reads plus its writes. For Codex, OpenAI caches a prompt from 1,024
tokens in 128-token steps, and a prompt's rendered end differs once another
message follows it, so a request can reuse at most its predecessor's prompt less
128 tokens, rounded down to a step; on real transcripts nine in ten Codex
requests that read less than the whole prompt missed exactly that one step.
The tokens lost are that reusable prefix less what the request read, but never
more than what it wrote or sent uncached, so a compacted prompt counts only
what it sent again. Whether the prompt's total grew or shrank does not matter:
a full rewrite after the cache expired keeps reads plus writes the same or
larger and still counts whole. Those tokens are priced where the request's
prompt placed them, cache writes and then ordinary input, less what reading
them would have cost; a request without prices for its model, tier or cache
lifetimes is counted and left unpriced. A request whose cache reads were not
recorded is not compared, and its session's cache reads and hit ratio are null.

The cause is the first of these that holds:

1. `control_change`: the model, the recorded reasoning effort or the recorded
   speed (for Codex, the requested speed or service tier, each alias of a tier
   counted as that tier) differs from the predecessor's; a compaction was recorded between
   them; or the prompt is shorter than the predecessor's reusable prefix
   (`truncation`), as when old tool results are cleared.
2. `tool_wait_ttl`: the gap from the predecessor's start passed the cache's
   lifetime, and a tool call the predecessor's reply made returned after the
   lifetime ended. Only Claude Code and Codex calls with a recorded result
   count. Claude Code records a request before its reply's calls and Codex
   after them, so a Codex call belongs to the first request recorded after it.
3. `idle_ttl`: the gap passed the lifetime with no such call.
4. `prefix_bust`: within the lifetime, with nothing above changed. The prefix
   itself changed, as when an instruction or memory file was edited mid-session
   or a tool or MCP server's schema changed, or the provider dropped the cache
   early; the transcript cannot tell which.

A Claude Code request's lifetime is the one its predecessor wrote, else the one
it wrote, else 5 minutes, the shortest. A Codex request's is the longest its
cached prefix was written with: 12 hours for 12-hour retention, 30 minutes for
a write without it, as models that bill writes record, else 5 minutes, the
shortest OpenAI documents keeping a prefix unused. A request that read none of
its prompt rewrote the whole prefix, so its writes' lifetime replaces the
longer ones before it.

**Tool results.** Transcripts record each request's input, not each tool
result's, so a result's tokens are estimated as a quarter of its text's bytes:
a string result, or the `text` of each content block. Images and other media
count nothing, so screenshot-heavy tools are undercounted. A result sits in
later prompts right after the request that called it: after that request's input
and its whole output, since the result returns within the caller's turn, whose
visible reply, tool calls and reasoning (Claude's thinking during a tool loop,
OpenAI's in-turn reasoning items) all stay in the next prompt, the same offset
context gives a new result, and after any earlier result of the same request. Every later request
in the session carries it until a compaction is recorded or a prompt is too
short to hold it, as after a cleared result; carrying stops there, even if the
prompt grows past it again. A Codex fork's copy of a prompt too short to hold
it ends it in the fork too. A result's carriers in its source and in each fork
that copied it count as one result, in the source session. Each carrying
request pays for the result's tokens at the prices of the spans they sit in: cache reads, cache writes, then ordinary
input, so a Codex request that read none of its prompt from the cache pays
ordinary input for them. A result whose estimated span crosses from one price
to another in a carrying prompt, or that an unpriced request carried, has no
cost of its own (`costUsd` is null), since an estimated size cannot place the
boundary; its tool's total still prices each priced part, and counts in
`unpriced` the results an unpriced request carried, whose total is then a lower
bound. A tool result's error flag is Claude Code's `is_error`; Codex
records none on a result. A Codex session's tool errors are the commands, MCP
calls and file edits Codex recorded as failed when they finished, which name no
call, so a Codex result's own flag stays null; a session with no such record has
null errors. A Codex tool is named with its MCP server or namespace, as the
context checks name it.

**Sessions.** A session's cost is every request's price in the window, a lower
bound (`complete` false, counted in `totals.incomplete`) when a request could
not be priced or one of its files had unreadable or unfinished lines. A session
in scope with no readable request in the window but such a line, which may have
held one, counts in `totals.incomplete` alone. Its first prompt counts only when
the session's recorded start is in the window and it holds no records copied
from another session, as a Codex fork's first prompt is the history it copied. A streak is
the most calls to one tool in a row, by start time, with no other tool
between, and one call is no streak. A Claude subagent, or a Codex thread
spawned from another, is a subagent.

**Bounds.** Every list is ranked by its measure, priced findings first by
dollars and unpriced ones after by tokens, and cut to the limit, dropping
entries whose measure is zero. Each SSH destination sends its rankings cut the
same way, which loses nothing, since the top entries across hosts are among each
host's own; it sends every tool's total uncut, zeros included, so totals add
across hosts before the tool ranking is cut. Tool names are kept only when they are
short labels of letters, digits and `_.:/@<>+-`; anything else is `unrecorded`.

## Transcript retention

`Profile.retention`, a Claude-only control, is `cleanupPeriodDays` from the managed
file, else the user file, else 30 days (the user file's key, marked default). A value
that is not a whole number of at least 1 owns the setting with no days, and has no
card, and a T3 instance with disabled or unresolved settings has none either. The disk figure is the sum of the sizes of the Claude transcripts the scan read
for the profiles whose line shares that owner, counted once per file; transcripts
the scan did not read, and the other files Claude Code sweeps, are not in it.

## Bash timeout cap

The Bash cap, a `vibes` card and no check of `doctor`'s, uses `Profile.bash`, resolved from user and
managed settings `env` and the active profile's shell environment. For a terminal
launch, settings `env` overrides inherited shell values.
Like Claude Code, a value parses as a leading integer or an integral exponent
form, and anything else, zero or negative falls back to the default (600000 ms
maximum, 120000 ms default timeout). The effective cap is the larger of the two,
so lowering only the maximum cannot override a larger default; the replacement
names both when needed. Project and local settings are not read for it.
The advised cap is 4 minutes under a 5m TTL and 55 minutes under 1h, leaving
room for the starting request's output and the reply (`safe_cap` in
`src/bash.rs`). The margin is a guess, so the cap is advice with no verdict:
any other cap, lower or higher, is advised to it, and none changes `doctor`'s
exit code.

The compared TTL is the resolved current main-agent TTL (`promptCacheTtl`, its
environment overrides, or a default from the cloud provider or from how
`doctor` was told the profile pays), else the write lifetime of
the latest selected main-agent request, and never the main-agent TTL check's
verdict; with none, or when recorded projects set the main TTL
differently, no cap is advised. Claude Code 2.1.319 moves
commands in async subagents with a 5m cache to the background after 3 minutes
on its own, so the subagent TTL does not set the cap.

The reader keeps three facts per Claude `Bash` call in `StructuralEvent.shell`:
`background` from `run_in_background`, `polls` when the command's words include
`sleep`, `do` and a `while`, `until` or `for` loop, and `timed_out` when the
result's `toolUseResult.timedOutAfterMs` is a number and the message holds one
tool result. The command and its output are never retained. A wait runs from
the request that started the call to its result. It is long when it reaches the
lifetime that request wrote, else the compared TTL. Its miss is
`min(write, prefix - read)` tokens of the next request in the same session,
where `prefix` is the starting request's total input, priced at its recorded
write lifetime's rate minus the read rate. A missing next request, usage, write
split or price leaves that wait's cost unknown, and the known subtotal is kept.
There is no savings estimate: a lower cap adds background polls whose
reads the transcripts cannot predict.

Sources, checked 2026-11-08:
[Claude environment variables](https://code.claude.com/docs/en/env-vars),
[tools reference](https://code.claude.com/docs/en/tools-reference) and
[prompt caching](https://code.claude.com/docs/en/prompt-caching).

## Main-session effort

The `main-effort` check resolves each line's main-session default effort
from today's settings, read where auto memory's are: at the latest main-session
request's working directory, or from the user and managed files when none is
recorded, the managed file only when no admin-console cache replaces it (see
[Auto memory](#auto-memory)). The model is `ANTHROPIC_MODEL` or the highest settings file's
`model` for Claude, or the highest config layer's `model` for Codex, else the
model the latest main session ran most, which a null Claude `model` also falls
back to, its owner marked as such. A Claude alias such as `opus` resolves
to that session's model when it is in the alias's family, else the line is
unknown. Under an `availableModels` list that narrows the alias's family, it
resolves to the newest version the list names exactly when no version prefix
of the same or a newer major could reach past it, else to that session's
model when the list permits it, else it is unknown; a list that blocks the
family leaves it unknown too.

Claude follows its
[model configuration docs](https://code.claude.com/docs/en/model-config#adjust-effort-level),
checked 2026-12-25, first match winning:

1. `CLAUDE_CODE_EFFORT_LEVEL`, from the shell or a settings file's `env`, the
   only source that can name `max`. `auto` or `unset` sends no level, so the
   API's default applies.
2. A level picked in a session or passed with `--effort`, which history does
   not record; the recorded efforts show what ran.
3. The highest-precedence settings file (user, project, local, managed) that
   sets the model's `modelSettings.<model>.effortLevel` or a top-level
   `effortLevel` that applies to it. Within a file the model's own level wins.
   Opus and Sonnet 5.5 and 5.6, Haiku 5.5 and Fable 5.2 ignore the older
   top-level `effortLevel` in the user file. Settings accept `low` through
   `xhigh`. Any other value is an error.
4. The model's default (`claude_model` in `src/effort.rs`) is `medium` for
   Fable 5.2, Opus and Sonnet 5.5 and 5.6, and Haiku 5.5. It is `xhigh` for
   Opus 4.7 and `high` for the other models in the docs' effort table.
   Older models the table lists without effort support take no level.
   A model it does not list leaves the line unknown.

Opus 5.6 and Sonnet 5.6 require Claude Code 2.1.354. Each reads its own
`modelSettings` entry, so a level saved for 5.5 does not carry over.

The level then runs at the highest level the model supports at or below it
(`xhigh` runs as `high` on Opus 4.6 and Sonnet 4.6), lowered to the lowest
`maxEffortLevel` any settings file sets for the model, where a model's own
`modelSettings` entry replaces its file's top-level cap and `max` sets none.
With `auto` and a cap below `max`, Claude Code sends the model's default
lowered to the cap. A Claude Enterprise per-role cap is recorded in no local
file, so first-party lines say it could lower the level further.

From Claude Code 2.1.340, a managed `lockedEffortLevel` replaces every level
above, including `CLAUDE_CODE_EFFORT_LEVEL`, and owns the line; only
`maxEffortLevel` caps in managed settings still lower it, and user, project
and local caps don't apply. It takes `low` to `xhigh`, which a model without
`xhigh` runs as `high`; any other value is an error here, which Claude Code
ignores with a warning, and a lock outside managed settings is ignored. This
was checked by running 2.1.340 against a stub API with the lock in a managed
file; 2.1.339 ignores it.

Claude Code takes the key from the first managed source that delivers any
policy: the admin console's settings (or a gateway's), then an MDM profile or
HKLM registry value, then the managed file merged with `managed-settings.d`. A
missing managed file doesn't prove no lock applies, so the lock decides the
line only when the latest settled main-session request recorded 2.1.340 or
later, the managed file sets it, and the admin console's cache,
`remote-settings.json` in the profile's root, delivers no policy. A cache that
delivers any policy but no lock is taken as in force, as it is for the model,
effort and allowlist, so no lock applies. The level is
unknown, and the `Main-session default` card withheld, when the cache sets the
lock (it may be stale) or can't be read; when, with no cache policy, a
`managed-settings.d` JSON file or a macOS
`com.anthropic.claudecode` managed preferences file exists, since token-max
reads neither; or when a lock may apply and the version isn't recorded. A
model that takes no level, such as Haiku 4.5, keeps its line, but the card's
switch to the pick becomes a step by hand, since the pick's level may be
locked. A recorded version before 2.1.340 keeps the precedence above. The Windows
registry is not read, so an HKLM or HKCU lock there goes unseen: the line shows
the level the lock replaces, and the card still offers an edit the lock
overrides, as the model-allowlist cards do for a registry list.

For new local Codex threads, the line shows the [saved default](https://developers.openai.com/codex/config-file/config-reference/).
For each of `model` and `model_reasoning_effort` independently, the highest
layer setting it under `[models.new_thread]` wins (system, user, then trusted
project layers in increasing order). Only a field absent from that table
across all layers falls back to its highest top-level setting. For example,
a system new-thread model beats a top-level project model, while the project
can still set the effort. With no configured model the recorded model stands
in. With no configured effort the model's `default_reasoning_level` in
`models_cache.json` in the Codex home applies. An unreadable catalog or
missing model then leaves the effort unknown.

Per-run CLI overrides can bypass the table. The scan neither observes those
arguments nor infers them from recorded models. A named profile file or legacy
`[profiles.NAME]` makes the line unknown if it sets either field or selection
alone could bypass a new-thread field. So does a project layer of unknown
trust setting either field, or, when a named profile can change project roots
or trust, any such layer above the directory. T3's thread selection stays
unknown. Details show each profile's configured `plan_mode_reasoning_effort`
and its owner separately. History does not identify Plan-mode turns for
separate pricing, so this setting changes no main-effort verdict or grouping.

Antigravity saves one default for both, `model` in the CLI's `settings.json`,
which `/model` and `/effort` write as the model's label, such as
`Gemini 4 Neon (High)`; a session's `--model` and `--effort` are not saved
([CLI reference](https://antigravity.google/docs/cli/reference) and
[`/effort`](https://antigravity.google/docs/cli/commands/effort), checked
2026-11-30). The label's parenthesized effort is split off, and a slug such as
`gemini-4-neon-high`, which `--model` also takes, is split as a recorded one
is. A label with no effort, such as `Gemini 3.8 Flash`, runs at the server's
default for that model, and with no saved `model` Antigravity runs the default
model and effort the account's plan gives; neither is in any local file, so
those lines are unknown. A Gemini label Antigravity offers is named by its
catalog ID, `gemini-4-neon`, as the recorded pairs are. An Orchestrator model,
such as `Orchestrator (Neon)`, plans and executes on two models that
`orchestrator` in the same file sets; both default to `high` from agy 1.5.15,
so the line names `orchestrator` and runs at `high` until it is set, when the
newest run the root's logs show is 1.5.15 or later, and is unknown otherwise.
Once set, `/model` saves each role's label under `orchestrator.planner` and
`orchestrator.executor` (agy 1.5.20, checked 2026-11-30), split as `model`'s
is, and the line names both roles' models and their efforts, as one level when
they share it; `model` keeps a label such as `Orchestrator (Neon)` whatever
planner is picked, so the roles name the models. A role missing, not a string,
or with no effort leaves the line unknown. A
`settings.json` saved with a byte order mark is read, as agy reads it; one that
doesn't parse, or a `model` that isn't a string, leaves only this line
unknown. Kixel picks no Antigravity default, so these lines get no
`Main-session default` card.

The recorded pairs come from main-session requests in the window: Claude's
per-record `effort` or its request's `output_config.effort`, Codex's turn
context, and the effort Antigravity's recorded model ends in, priced like any
request. An Orchestrator conversation's pairs show both its planner's and its
executor's requests.

## Subagent models

`Report.subagents` gives each Claude subagent type, Codex agent role, OpenCode
subagent and Antigravity agent one
line per set of profiles: its runs (subagent transcripts), requests, cost, the
recorded models and efforts, where each run's model came from, and the same
recorded tokens on the provider's cheapest current model. The lines are
evidence only. They never recommend a model, offer no change
and never change the exit code: a cheaper model or lower effort trades
capability, and the main agent's extra work after a weaker subagent lands in
its own requests, where transcripts cannot attribute it. Claude's built-in
Explore, when it ran off Haiku, gets a `vibes` card citing Anthropic's model guide
(checked 2026-11-14), equally verdict-free, whose agent file is a step by hand
because the built-in's system prompt is unpublished (Claude Code's subagent
docs, checked 2026-11-23, give only its tools). When runs in
different projects, or profiles sharing the history, are set by different files,
the model and effort settings name each.

The reader names a Claude subagent from the `agentType`, `isBuiltIn`, `isFork`,
`model` and `effort` keys of the `agent-*.meta.json` beside its transcript, and
never its `description`. Without that file, the records' `attributionAgent` or
`querySource` `agent:builtin:<type>` names it. A Codex thread is named by its
`source.subagent.thread_spawn.agent_role`, null meaning `default`; other
subagent sources, such as `review`, keep their source name and are marked
native, so a role named `review` stays its own line. token-max does not model
how Codex picks the model of a native source other than `review`, so those
runs are unknown. Each request keeps
its recorded effort: Claude's per-record `effort`, Codex's `turn_context`
`effort` or applied `reasoning_effort`.

A run's model source follows Claude Code 2.1.322: the Agent call's `model`,
then the agent definition's `model:`, then `CLAUDE_CODE_SUBAGENT_MODEL`, then
the main model. `CLAUDE_CODE_SUBAGENT_MODEL_FORCE` drops the call and definition
models, so the line then names the variable as the setting to change. A user or project agent file with a built-in's name replaces it. Built-in
Explore and Plan say `inherit`, so only `CLAUDE_CODE_SUBAGENT_MODEL_FORCE` lets
the variable reach them; Explore is
capped at Opus on the first-party API when the main model ranks above it
(Fable, Mythos), unless
`CLAUDE_CODE_DISABLE_EXPLORE_INHERIT_CAP` is set, and ran on Haiku before
Claude Code 2.1.198. Forks always run on the main model. Codex 0.167 applies an
agent role file's `model`, then the `spawn_agent` call's `model`, then
`[agents] default_subagent_model`, then the parent thread's model; a review uses
`review_model`, else its parent's model, or the configured session model when
the parent model is unrecorded. That fallback uses the same new-thread model
precedence at the review's directory. A Codex subagent's parent is the
thread its `session_meta` names: the spawning thread, or for a review its root
`session_id`. Efforts follow the same order with
Claude's `effort:` and `CLAUDE_CODE_SUBAGENT_EFFORT`, and Codex's
`model_reasoning_effort` and `default_subagent_reasoning_effort`.

History records the requested call model but not the settings, so the source
reads today's agent files and settings at each run's recorded working
directory, then checks the rule against the recorded model and the parent's
model at spawn. For Claude these are the profile's `agents/` and settings, and
each directory's `.claude/agents/` up to its Git root and project and local
settings. Codex loads its system, user and project config layers as 0.167
does: each layer's `[agents.<role>] config_file` and `agents/*.toml` role files
(a file's own `name` wins over its declaration; a later layer's role replaces
an earlier one; a role without a description is ignored, and one declared
with a description but no role file runs on the default subagent model or the
parent's), and project layers
only for a project its config trusts. A project whose layers change the
subagent settings but whose trust is not recorded makes its runs unknown, and
so does a named profile (`NAME.config.toml`, or a legacy `[profiles.NAME]`
table) that sets `[agents]`, `review_model`, `project_root_markers` or
`projects`, since history does not record
which `--profile` a run used. The setting lines then name the files that may
override them. A
directory that no longer exists uses the profile's controls. A run's start and
its parent's model come from all scanned history, including requests before
`--since`. A run is unknown when its agent file changed after it started,
no current file defines a custom type, the version or parent model is not
recorded, or the recorded model is not what the rule gives, for example after
a setting changed or a Codex `spawn_agent` call asked for another model.
Agent files are read for their frontmatter `name`, `model` and `effort` only,
as YAML scalars without trailing comments.

An OpenCode subagent is named by its session's agent name. A run credits a
definition (`agents.<name>.model`, or OpenCode 1's `agent.<name>.model`) only
when the file that defines it has not changed since the run started and both
the recorded model and its provider match; a changed or mismatched definition
leaves the run's model source unknown, and only an agent with no definition
inherits the spawning session's model. Requests compare against the cheapest
current model on that provider, leaving requests from another provider unpriced
in the comparison.

An Antigravity subagent is named by its conversation's `agent_name` in
`conversation_summaries.db`. A custom agent's file, wherever the scan finds
Antigravity's customization roots (see
[Antigravity](reference.md#antigravity)), names its model with a frontmatter
`model:` tier, `flash` or `pro`, or `inherit`, the default, which runs on the
parent's model ([subagent docs](https://antigravity.google/docs/subagents),
checked 2026-11-30). A tier's model follows Antigravity's catalog, so a run is
credited to its file's tier without checking the recorded model; an inherited
one must match the parent's, and any other value leaves the run unknown. A
workspace's agent files apply only to conversations in that workspace, ahead
of those every conversation finds. The built-in `pro` and `flash` run their own tier
and `self` clones the agent that started it; Antigravity documents no setting
that changes a built-in's model, nor the models of `research`, `browser` and
`image-generator`, whose runs are unknown. A run is unknown, too, when the
agent files of its name that apply to it disagree, since Antigravity doesn't
document which wins, or when one changed after it started. Agent files take no effort, and
Antigravity has no default subagent effort setting, so no `Subagent default`
card is shown.

The cheapest current model at the report date is, among the provider's catalog models that are not
deprecated, call tools and reply in text, the newest of each family with the
lowest output then input rate: the newest Haiku for Anthropic, the cheapest
current GPT for OpenAI (`Catalog::cheapest` in `src/prices.rs`, which also needs
known input, output and cache-read rates). For Antigravity only the Gemini
models its [model docs](https://antigravity.google/docs/models) list, checked
2026-11-30 (`OFFERED` in `src/antigravity.rs`), compete, which makes it
Gemini 3.8 Flash. The reprice swaps only the model on each recorded part,
keeping its tokens, cache categories, speed and geography, so it assumes the
same turns. A type already on that model is not repriced. A lower effort changes
the output tokens, so its cost is not measured.

Sources, checked 2026-11-11: the Claude Code 2.1.322 binary and
[changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md)
(2.1.198, 2.1.284), and Codex
[0.167](https://github.com/openai/codex/tree/rust-v0.167.0/codex-rs/core/src/agent)
`child_config.rs` and `role.rs`.

## Fable weekly use

`Report.fable` gives each settings file of Claude profiles without a cloud
provider one entry, listing those profiles: its Fable requests, the requests
that recorded no model, the Fable requests it shares with a profile of another
file, and the request count and spend of each span. Spans are 7
days, counted back from the report's time to the window's start (the analysis
bound, else `--since`, else the earliest request read; earlier requests, and
any after the report's time, are left out), so the oldest may be shorter; a
request on a span's boundary belongs to the later span. Spans older than the
line's first Fable request are dropped, so a long history adds no empty
weeks. A model is Fable when its recorded ID contains `fable`. A request counts
when any of its parts ran on Fable, such as an advisor iteration under another
main model, and only those parts are priced; server-tool fees go with the
request's own model, and are unknown when it recorded none. A request that recorded no model, or an advisor
iteration that recorded none, is counted apart, as possibly Fable; beside a Fable part, such an advisor
iteration leaves its request unpriced, extrapolated like any other but never
below what it is known to cost. A request shared
by profiles of several files, as when two homes read the same transcripts,
counts in each, since each line describes one file's sessions; the line says
how many were shared, since whose they were is unknown.

The line is evidence with no verdict. Anthropic documents the cap as
a share of a weekly limit it publishes in neither tokens nor dollars, and says
Fable draws that limit faster than other models without a rate, so neither the
share of the cap used nor whether it was reached can be derived. Requests made
after the cap, paid with usage credits, are not marked in transcripts and stay
in the figures. token-max never reads which plan a profile is signed in to, so
the rule is a `vibes` card stated for each plan, given whenever the window has a
Fable request, as
[Plans and API prices](reference.md#plans-and-api-prices) describes.
`--details` gives each line's spans with their unknown costs, the caveats
and the sources.

## Advisor model

`Profile.advisor` is resolved where `Profile.effort` is: the user and managed
settings (the managed file only when no admin-console cache replaces it), plus the project and local files of the profile's latest
main-session request's directory once T3 has attributed requests, with the active profile's shell environment, settings
`env` overriding it. `advisorModel` comes from the highest scope that sets it;
a null there sets no advisor, as a settings merge does, a non-string or a
string that is neither an alias nor a Claude model ID of a family that can
advise is set but blocked, kept as its kind alone (only the card reads it,
so it fails no scan),
and an empty name sets no advisor. What stops an advisor loading is checked in Claude Code's order: the
tool turned off, then an unsupported provider, then a variable that turns off
feature-flag fetching, which Claude Platform on AWS and Claude Models on
Google Cloud (Anthropic managed) don't need. T3 instances have none.

The pairing table has explicit rows for Opus 5.6 and Sonnet 5.6. Their
accepted Opus and Sonnet advisor IDs start at 5.6, while an unlisted main or
advisor model stays unjudged.

`Profile.allowlist` is Claude Code's `availableModels`, read from the same
scopes: the managed file's list alone when it sets one, else the user,
project and local lists concatenated without duplicates, each file once. A
nonempty admin-console cache is Claude Code's one managed source, so then the
managed file's `availableModels`, `deniedModels` and `availableModelsMatch`
are not read for it. A
null sets no list. `Allowlist::Unknown` holds why the list can't be judged:
the admin console's cached settings (`remote-settings.json` in the profile's
directory) set one or can't be read, the managed file or that cache sets
`deniedModels` or `availableModelsMatch`, or a value is not a list of strings. An `advisorModel`
the list blocks is blocked, last in Claude Code's order. `allowlist::Verdict`
matches a model by Claude Code's rules, lowercased and without a
context-window suffix: a family entry permits its family unless a version
prefix or full ID in that family is listed; a version prefix permits itself
and the IDs that extend it by `-` segments. An alias the list narrows to
specific entries is `Narrowed`, since it runs on the newest permitted
version; an entry that is neither a family nor a well-formed Claude model ID
leaves any model it may permit `Unknown`, a narrowed alias included, and is
never quoted. The Advisor model card checks the lists of every profile its
`advisorModel` edit reaches, each against that profile's own main model. The Main-session default card checks the lists of every
profile whose effective model the edit would change: one whose `model`
setting the edit writes, matched by resolved file and key, a null included,
and one that reads the edited file, such as a home-directory session reading
another profile's user file as its project's, unless a file above it names
its model. A file the edit would create matches through its directory.

`vibes` gives one card to each group of profiles that share the
`advisorModel` owner, the resolved main-session default and the setting that
names it, what stops the advisor, and the allowlist, and `Report.advisor` one entry to each
such line, then to the lines below. A request counts when it recorded an `advisor_message` iteration,
each iteration is a call, and only those iterations are priced, at the model
the iteration names (one that names none stays unknown, never the
executor's). An iteration records no service tier, so it takes its
executor's: standard when every executor iteration of its request records
standard (its message iterations, or its compaction ones only when it has
none, as in a summary request), since Priority Tier is committed per model, and
unknown when one is another tier. When an executor iteration records no tier, such
as in a reply through a gateway that strips it, the call is standard only on a
request priced as Anthropic's API (a custom `ANTHROPIC_BASE_URL` included, whose
upstream the record does not name) that has an executor iteration and whose
iterations, a compaction one included, show no other tier; on another provider, or
with no executor iteration, it is unknown. Its executor iterations follow the
same rule, as [Replay semantics](#replay-semantics) states for Claude pricing. Unpriced requests are
extrapolated from the priced ones, never below what each is known to cost.
A T3 instance's requests count on the first line whose `advisorModel` its
settings file owns, since its threads read that file; a line whose owner is
another file, such as a project's, takes none, nor does any line take an
instance whose launch settings, unresolved, may replace that file. The rest get a line per
settings file of their own, with no card, naming that file's `advisorModel`
labeled as a home setting a project may override (a thread's project may set
its own, which the line doesn't resolve, the per-profile approximation native
lines make too) or, for unresolved launch settings, no setting, and a T3 instance removed from T3's
settings a line of its own for the requests its history still names. A
request naming profiles on several lines counts on none of them but once on a
shared entry for that set of lines, whose profiles are theirs together, and
each of those lines counts it as shared. A request on a T3 line whose owner T3
could not settle, such as a native session in a scan of only `--t3-dir`,
moves to a shared entry for that line alone the same way. A compact request's `advisor_message`
iterations, and those of a request a compaction boundary links to, stay
advisor calls rather than summary work. The suggested
advisor is `advisor::pick`: Opus above Haiku 4.5 or later and Sonnet 4.6 or
later, Fable above Opus 4.6 or later, none above Fable, by the main model's
canonical ID.

## Messages from other sessions

The reader marks three kinds of record, keeping no text. A Claude `user`
record whose `origin.kind` is `peer` and that carries no `origin.senderTaskId`
is a message from another session that started a turn: Claude Code delivers
one to an idle session as a new turn (seen in 2.1.275 through 2.1.325; from
2.1.280 on it also records `turnOrigin: "peer"`). An idle notice, a meta
`user` record with no `origin` whose text opens with Claude Code's fixed
`[Cross-session idle notice]`, starts one the same way. A `queued_command`
attachment with such an origin, or such a notice, was read between tool
calls of a running turn. A peer record with `senderTaskId` is a subagent
reporting to its own session, which Claude Code 2.1.322 enqueues without the
`crossSessionInbound` gate; like a scheduled task or other meta record with a
`turnOrigin`, it starts a turn that only bounds the one before it. Records
copied into a forked transcript share their `uuid` and count once.

A message's turn runs from its record to the next record in its session that
starts a turn: a typed or SDK prompt, a task notification, another message or
one of those meta turns. A compaction summary carries its turn's `turnOrigin`
but continues that turn, so it starts none, for every check. The turn's
requests are its session's in that span, an unlinked API attempt among them
as unpriced, and every request of each subagent whose first request falls in
it, since a background subagent outlives the turn that started it; its first
request is found in earlier history too, so one started before the window is
never taken for the message's. A turn read in several sessions, as a forked
transcript copies it, gathers its requests in each, and a request in two such
turns, as a subagent resumed by a later one, counts once. Only deliveries and
requests in the analysis window count. A delivery not marked meta, which no
recorded client writes, also starts a prompt turn for the other checks. The
cost extrapolates over unpriced requests as other figures do.

`crossSessionInbound` resolves as the settings reference gives it: managed
settings, then user settings, the first value found; then a project or local
value, only where it is stricter (`refuse` over `hold` over `accept`). A
repository value as strict as the user's names the repository file, as Claude
Code does; one as strict as managed settings' leaves them named. A value
Claude Code does not recognize fails the scan in the file that sets it.
Project and local files are read at the latest main-session request's working
directory, as auto memory's are, once T3 has attributed requests, so a T3
instance reads its own sessions' directory and a request whose owner T3 can't
settle decides for no profile; without an existing one, user and managed
settings decide. A `--settings` flag outranks the user's file and is not recorded, and
a T3 instance whose launch settings are unresolved gets the line unknown.
