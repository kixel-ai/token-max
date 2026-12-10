# [S] Bound decoded memory on SSH sessions wire streams

## Goal

`wire::Stream` bounds decoded allocation size (not only serialized wire bytes)
when reading `Limit::SESSIONS` responses from an `--ssh` destination, so a
hostile destination cannot amplify a compact JSON payload into excessive host
memory use.

## Plan

Split from the re-review backlog ([kixel-ai/token-max#318](https://github.com/kixel-ai/token-max/pull/318),
originating in [kixel-ai/token-max#270](https://github.com/kixel-ai/token-max/pull/270));
verified present on `main` (`src/wire.rs:296, 367-391`). Name
[kixel-ai/token-max#270](https://github.com/kixel-ai/token-max/pull/270) under
`## Caused by`.

- Today `Budget<R>` (`src/wire.rs:362-391`) caps raw bytes read (`Limit::SESSIONS`
  is 256 MiB), which still permits a hostile peer to send tiny JSON tokens
  (for example, millions of empty arrays/objects or escaped strings) that
  decode into far larger `Vec`/`String` allocations.
- Enforce an explicit cap on decoded element counts / estimated allocation
  budget while deserializing `Sessions` (or stream session rows incrementally
  with a bounded count and per-row size check) in `src/wire.rs` and `src/ssh.rs`,
  failing loudly with a typed `wire::Error::Exceeded` rather than OOMing.
- Verify with a synthetic hostile-payload test in `src/wire.rs` (compact wire
  bytes under `Limit::SESSIONS` that exceed the decoded bound) and `just check`.
