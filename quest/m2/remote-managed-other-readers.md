# [M] Drop the managed settings file for the remaining Claude readers under a remote policy

## Goal

[kixel-ai/token-max#469](https://github.com/kixel-ai/token-max/pull/469) leaves the
on-disk managed settings file out of the model, effort, auto memory, advisor and
allowlist readers when a profile's nonempty `remote-settings.json` makes the admin
console Claude Code's one managed source, and leaves effort and memory unresolved when
that cache sets a key they read. Every other reader that takes the managed file
(`managed_settings_file`) still reads it without checking the cache: prompt-cache TTLs
(`ttl_controls`), `crossSessionInbound` (`discover_inbound`), the switches managed
settings turn off (`DiscoveryOptions::policy_off`), and the compaction, idle, LSP and
subagent controls among them. Apply the same rule to each (a cache that can't be read
leaves the managed file in place; a cache that sets a key a reader resolves leaves it
unresolved, since the cache may be stale), including an `advisorModel` the cache sets,
which `AdvisorControl` has no way to mark unknown yet. A managed file that can't be
parsed then fails no reader the cache replaces it for. Cover each with synthetic
discovery tests and update the docs that name the managed file for them.
