# [L] Reuse measured evidence on repeat doctor scans

## Goal

An ordinary repeat run automatically reuses measured evidence on the local
host. Unchanged histories and histories with a small update both produce the
fresh scan's report, details and exit status sooner.

## Plan

The maintainer chose an automatic, disposable cache so ordinary reruns benefit
without setup. Removing it must be enough to get a fresh scan. Store only the
derived evidence needed for reuse, never prompt or reply text. Give the scan
cache its own directory so clearing it preserves downloaded binaries and
prices. Scope it to local doctor scans. Measure its disk footprint and the
cost of populating it.

Establish which inputs each cached result depends on, including cross-session
replay and T3 attribution. Account for appended, replaced and removed sources,
SQLite changes still in the WAL, settings, prices, report options and changes
to how the binary interprets the evidence. Key reuse across builds on the
analyzer fingerprint planned for SSH stand-ins (all analyzer sources, the
original Cargo manifest and Cargo.lock). The SSH wire fingerprint alone
misses replay changes. Concurrent or interrupted runs must not publish
partial results.

Differentially check incremental runs against fresh scans over the same
changing synthetic inputs, including a partially written record completed
between runs. Measure unchanged and small-update release runs separately on
a large local history. Record how much input each rereads so an apparent win
from the filesystem cache can be distinguished from work actually avoided.
