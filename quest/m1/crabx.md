# [M] Offer crabx as the primary way to run and install token-max, retire run scripts, and add zero-network stub

## Goal

max.kixel.me opens on a `node` tab showing `npx @kixel/crabx token-max doctor`,
followed by a `crabx` tab and `macOS / Linux` and `Windows` install tabs using
`install.sh` / `install.ps1` (which delegate to crabx's installers). The old downloading `run.sh` and `run.ps1` scripts (and their `Cargo.toml`
`include` entries) are retired and replaced on `site/public/` by small stubs
that print the `crabx` / `install.sh` replacement (`run.sh` exits non-zero;
`run.ps1` throws an error instead of calling `exit` so `irm ... | iex` keeps
the caller's PowerShell session open) so already-published 0.1.0 links never
hit a silent 404. An HTML comment stub in `site/public/index.html`
holds bullet notes for the maintainer's zero-network selling point without
exposing placeholder text on the live page. The README and `docs/reference.md`
list the same install/run paths (`crabx`, Cargo, Nix). Run through crabx,
`doctor` is interactive on Linux, macOS and Windows. Non-goals: publishing
token-max to npm itself, and holding back 0.1.0 for this.

## Plan

Decided 2026-11-24 (maintainer, /quest-plan):

- ✅ crabx in addition to `run.sh` and `run.ps1` (rejected: replacing them;
  drop). crabx checks token-max's GitHub attestation and works the same on
  every OS, but it needs Node for `npx`, and the run scripts need nothing.
- ✅ Tabs in this order: `node`, `crabx`, `macOS / Linux`, `Windows`. The
  `node` tab runs `npx @kixel/crabx token-max doctor` and installs with
  `npx @kixel/crabx install token-max`; the `crabx` tab runs
  `crabx token-max doctor` and installs with `crabx install token-max`. Each
  install line is followed by `token-max doctor --ssh devbox`, as today.
- ✅ The page always opens on `node` (rejected: opening on the run script for
  the detected OS). That line is the same on every OS, so `site.js` no longer
  detects Windows.
- ✅ m1, gating [the promotion](/quest/m2/promote-site.md), so the page the
  maintainer announces shows these tabs (rejected: m2 without gating
  anything). The 0.1.0 release doesn't wait for it.

Decided 2026-11-25 (maintainer, /quest-plan): ✅ token-max moves to crabx's pipeline
(the switch) before 0.1.0, the first release crabx runs. The
crabx release this quest waited on (musl fallback and `crabx install`) shipped as crabx 0.2.0,
which also refuses an author attestation signed from a branch, as 0.0.1's is. The run-script tabs stay, but their "Or install it" lines become max.kixel.me's
`/install.sh` and `/install.ps1`, which now install through crabx's installers, so their
directory and `PATH` handling are crabx's, not cargo-dist's. The 2026-11-24 decision that
0.1.0 doesn't wait for this quest stands, but 0.1.0 now waits for the switch.

Found while planning: on 2026-11-24, `npx @kixel/crabx token-max --version`
on x86_64 glibc Linux failed with `no usable prebuilt release for
token-max@0.0.1 on x86_64-unknown-linux-gnu`. crabx 0.1.0 only tries the
host's exact target, and token-max ships static musl builds for Linux.
crabx 0.2.0 falls back to musl.

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit): ✅ retire
`site/public/run.sh`, `site/public/run.ps1`, and `tests/run_script.rs`
completely (`crabx`, Cargo, and Nix only; rejected: keep `run.sh`/`run.ps1` as
a no-Node/Alpine fallback), superseding the 2026-11-24 decision to keep the run
scripts. Also add a zero-network (except `--ssh`) selling-point stub on
`max.kixel.me` (headings and bullet notes only, for the maintainer's own copy).
Note a cross-repo follow-up for `kixel-ai/crabx` if Alpine/musl static builds
are needed there.

Recommendations:

- Replace `site/public/run.sh` and `site/public/run.ps1` with small retirement
  stubs that name the replacement commands (`npx @kixel/crabx token-max doctor`
  and `install.sh` / `install.ps1`) so links in the published 0.1.0 README,
  the 0.1.0 binary, and shared URLs never hit a 404: `run.sh` prints to stderr
  and exits non-zero; `run.ps1` calls `throw` (never `exit 1`, which closes
  the caller's PowerShell session under `irm ... | iex`), verified through
  `iex`. Drop both from `Cargo.toml` `include` and update `tests/run_script.rs`
  to test the stubs (or replace the old download-server harness). Keep
  `install.sh` and `install.ps1` (which delegate directly to `crabx`'s
  attested installers).
- The README's "Run this:" leads with `npx @kixel/crabx token-max doctor` and
  names `crabx`, `install.sh`/`install.ps1`, Cargo, and Nix for hosts without
  Node.
- The page's "Or install it" line says, for the selected tab, where `crabx`'s
  installer puts token-max and whether it adds that directory to `PATH`, so
  `token-max doctor --ssh devbox` doesn't surprise anyone with
  `command not found`.
- Keep the zero-network stub in an HTML comment in `site/public/index.html`
  (headings and bullet notes only, never visible on the live page until the
  maintainer writes their own copy in
  [site promotion](/quest/m2/promote-site.md)) covering: zero outbound
  network requests (except `--ssh` when you pass it), literally no HTTP or
  TLS client compiled into the binary (`Cargo.lock` checked in CI), bundled
  `models.dev` price snapshot (`--prices-file` override), and Linux network
  isolation + outbound-attempt CI proof.
- Retake `og.png` and update its `og:image:alt` so a shared link shows the
  npx line.
- Validate on the published 0.1.0 release (or a local build) so this quest
  can finish before 0.1.1 is published: run `npx @kixel/crabx token-max doctor`
  and answer a question on Linux, macOS and Windows; run
  `npx @kixel/crabx install token-max`, then `token-max --version` from a new
  shell; and preview `site/` locally with `wrangler dev`. (The published
  0.1.1 runtime checks, including `crabx token-max@0.1.1 --version` and
  production `wrangler deploy`, run in
  [Release 0.1.1](/quest/m1/release-0.1.1.md) after publication; the old
  `TOKEN_MAX_RELEASES` upgrade-guard check is removed because
  [zero-network](/quest/m1/zero-network.md) deletes `src/upgrade.rs`.)

## Required

- [Release 0.1.0](/quest/m1/release-0.1.md) - the first release crabx runs, built by crabx's pipeline, since crabx 0.2.0 refuses the branch-signed 0.0.1
- [Zero-network binary](/quest/m1/zero-network.md) - removes `src/upgrade.rs` and `ureq`, enabling the zero-network claim on the page
