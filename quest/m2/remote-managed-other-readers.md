# [M] Drop the managed settings file for the remaining Claude readers under a remote policy

## Goal

[kixel-ai/token-max#469](https://github.com/kixel-ai/token-max/pull/469) leaves the
on-disk managed settings file out of the model, effort, auto memory, advisor and
allowlist readers when a profile's nonempty `remote-settings.json` makes the admin
console Claude Code's one managed source. Every other reader that takes the managed
file (`managed_settings_file`) still reads it without checking that cache: prompt-cache
TTLs (`ttl_controls`), `crossSessionInbound` (`discover_inbound`), the switches managed
settings turn off (`DiscoveryOptions::disabled`), and the compaction, idle, LSP,
subagent and turn-end controls among them. Apply the same rule to each (a cache that
can't be read leaves the managed file in place), with synthetic discovery tests and
the docs that name the managed file for them.
