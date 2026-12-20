# Release preparation

token-max ships as the `token-max` crate on crates.io and as prebuilt
binaries on a GitHub Release with the same `v<version>` tag. No PR, tag, or
merge publishes a version; a push to `main` only lets the pipeline fill in
archives missing from versions crates.io already has. `Cargo.toml` is the
only version source and `--version` reports it.

The read-only `Check` workflow runs `just check` (formatting, clippy with
warnings as errors, the synthetic tests and `quest check`) on Linux, and the
tests on Windows. The macOS tests run after pushes to `main` (the `macOS`
workflow, which opens or updates a "macOS tests fail on main" issue when they
fail) and in the Check run a release makes. A newer push replaces a pending
macOS run, so an intermediate merge may go untested. A change only to `quest/`
and the agent docs (`AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md`) runs `quest check` alone. The
required `Check` job aggregates the results. It requires macOS only for a release
and Windows for every full build. Source must always succeed, so a
skipped draft run cannot satisfy the gate. PR jobs have no publication
credentials or OIDC permission.

Until queue cutover, PRs, GitHub merge groups and releases keep hosted
runners. Check also runs on pushes to `quest-queue/main/candidate`. It
compares the candidate against its merge base with `main` and runs a full
build even for an empty canary diff. Candidate builds call `windows.yml`
from `main` on the self-hosted `public-windows` runner. Only pushes by
`moq-bot[bot]` can run those tests. Check requires proof they ran and passed.

## Binaries

[crabx](https://github.com/kixel-ai/crabx)'s reusable release pipeline builds
and attests the binaries, so `crabx token-max` and crabx's installers run and
install them. `.github/workflows/binaries.yml` is its caller, as `crabx init`
writes it, pinned to a `pipeline-v` release's commit. On every push to `main`,
on `v*` and `*-v*` tags, daily and when dispatched, it builds each crates.io version published since
the file was added that lacks an archive, from Cargo's recorded commit. The
pipeline's own README covers how it builds, what it trusts and what it skips.

It builds every target on GitHub's runners: `x86_64` and `aarch64` Linux,
glibc (2.28) and static musl, both macOS, and `x86_64` and `aarch64`
Windows. Each release carries, per target, `token-max-<target>-v<version>.tgz`,
holding the binary (with its dependency list embedded by `cargo-auditable`) and
`THIRD-PARTY-NOTICES.txt` in a `token-max-<target>-v<version>/` directory, which
is also `cargo binstall`'s default layout. `doctor --ssh` fetches releases with
`crabx`, which needs glibc 2.28 or later. The archives' attestation names crabx's pipeline workflow as
signer, which `gh attestation verify <archive> --repo kixel-ai/token-max
--signer-workflow kixel-ai/crabx/.github/workflows/crabx.yml` checks. There
are no checksum files: one from the same release would show only that the
archive arrived whole, which `tar` and each consumer's `--version` check
catch, and the attestation is what shows where it came from.

The pipeline's publishing job needs `contents: write`, `id-token: write` and
`attestations: write`, which `binaries.yml` grants outside the protected
environments, since a reusable workflow's caller can't take an environment.
It runs no crate code and uploads only archives of versions crates.io
already has.

To move to a newer pipeline, point `binaries.yml` and the **Release**
workflow's `check` job at its `pipeline-v` tag's commit, which crabx's README
gives.

## max.kixel.me

`site/wrangler.jsonc` is a Cloudflare Worker serving `site/public/`, with only
static assets and no code:
`index.html`, `style.css` and `site.js` are the landing page, `fonts/` holds
its two OFL fonts subset to Latin, and `install.sh`, `install.ps1`, `run.sh`
and `run.ps1` are served as they are, so a release needs no deploy unless the
page changes. `install.sh` and `install.ps1` run crabx's installers
(`https://crabx.kixel.me/install.sh` and `.ps1`) for the `token-max` crate.
`run.sh` and `run.ps1` are retired stubs that only name the crabx and install
commands and fail, so links to 0.1.0's run scripts still explain where to go:
`run.sh` exits 1, and `run.ps1` throws rather than calling `exit`, which under
`irm ... | iex` would close the reader's PowerShell window.
`_headers` allows scripts, styles and fonts from the page's own origin only.
The page opens on the `node` tab, the same line on every OS; `site.js` adds
the copy button and plays the terminal; without it the tabs still switch and
the terminal shows the whole run.

The page is the maintainer's personal project: its header holds their avatar,
`avatar.webp` (their GitHub avatar at 96 pixels) linking to kixel.me, and
inline icons from
[Simple Icons](https://simpleicons.org) (CC0), since `_headers` allows only the
page's own origin.

The page's terminal is the maintainer's own `token-max doctor --defaults` over
the last 29 days across their hosts, run from `nixos` with `--ssh` for the
others, as HTML, with each host's EVERYTHING ELSE section cut to one line,
since that section is long and names project files that can belong to private
repositories, and each EDITS section cut the same way, since it names every
skill and tool an edit turns off, a project's own among them. The results section above it comes from the same run's total and
two more runs on a terminal too wide to wrap a change's row, since a wrapped row
can't be parsed reliably: the same answers again, for each setting's saving on
the subscription, and every profile answered as API. The shown run gives the usage boxes
(the hosts' tokens, requests, and spend at API prices from `--since` to the run;
a spend with unpriced requests stops the script) and the saving on the
subscription, also in dollars at API rates. The API run gives the saving at API
rates and the breakdown by setting. Each line's bar is green for what the
wide run with the same answers saved on profiles not answered as API, and
violet for the rest; a line with no green is tagged "API only".
The subscription column is the shown run's total, as the maintainer pays, so
it includes what the profiles they answered as API save, on every host; the
bars leave those out.
The API column's percent adds the total's two rounded percents, so it can be
one point off; `docs/results.md` and the README's top are
an earlier, fuller replay and need not match it. After a change to doctor's
questions or output, run it again from the repository root on `nixos` after
`cargo build --release`, saying how each host's Claude profiles pay as
`PROFILE=plan` or `PROFILE=api`, which it passes to doctor as `--billing`, a
destination's named after its host, and adding `--ssh kixtop` and its profiles
when the laptop is online:

```sh
python3 assets/demo/site.py site/public ~/.claude=plan ~/.claude-api-credits=api ~/.claude-personal.merged-20261106=api \
  desktop:~/.claude=plan desktop:~/.claude-api-credits=api fedora:~/.claude=plan \
  --since "$(date -u -d '29 days ago' +%F)" --ssh desktop --ssh fedora
```

The page types the command without its `--billing` answers and lists only
each harness's default profile on this host. It writes the run and the results into `index.html`, and the run's timing and the breakdown's bars into `style.css`. Read the
result before committing it: it is public, so it must name no private
repository, customer or project. The README's recording, `assets/demo/social.gif`,
runs on synthetic transcripts instead, and `assets/demo/social.tape`
regenerates it, along with `.tmp/social.mp4` for posting, on enough synthetic
sessions that the scan's progress shows. `og.png`, the link preview, is a
1200x630 screenshot of the page's top, from the logo through the run box.
Retake it after changing that part. The run box ends below 630 pixels at a
1200-pixel width, so take it at a 1280x672 viewport with a device scale
factor of 0.9375 (`agent-browser set
viewport 1280 672 0.9375`), in a headless browser: the agent Chrome's screenshots
time out.

Preview the page, its headers and redirects locally with
`nix shell nixpkgs#wrangler -c wrangler dev` from `site/`. After changing
`site/`, deploy by hand from that directory with a wrangler login for the
Cloudflare account that holds both kixel.me and kixel.ai:

```sh
nix shell nixpkgs#wrangler -c wrangler deploy
```

max.kixel.ai, the page's first host, answers every path with a 301 to the same
path and query on max.kixel.me, so shared `/install.sh` and `/run.sh` links keep
resolving (`/run.sh` to its retirement stub). `site/redirect/` is that Worker, named `max-kixel-ai` like the
assets-only Worker it replaced; deploy it the same way from its directory, only
when it changes.

The flake's default package builds from source and needs no release:
`nix run github:kixel-ai/token-max -- doctor`.

## Release setup

Two GitHub environments hold the release's write access, each restricted to
**only the branch `main`**:

- `github-releases` tags the release, creates it, dispatches the pipeline and
  marks the release latest (`contents: write` and `actions: write`). It holds
  no secrets.
- `crates-io` publishes the crate. Publication credentials live only in this
  environment, never in repository secrets, PR jobs, or checkout files.

crates.io creates a trusted publisher only for a crate that already exists,
so the first release publishes with a token:

1. For the first release, create a short-lived crates.io API token with the
   `publish-new` scope, store it as the `crates-io` environment secret
   `CARGO_BOOTSTRAP_TOKEN`, and dispatch with `bootstrap`. Revoke the token
   and delete the secret afterwards.
2. Then add a trusted publisher on the crate's crates.io settings for owner
   `kixel-ai`, repository `token-max`, workflow `release.yml` and
   environment `crates-io`. Later releases use the default `trusted` mode,
   where `rust-lang/crates-io-auth-action` exchanges the job's OIDC token
   for a temporary publish token and revokes it when the job ends.

An agent can drive Chrome through crates.io owner setup when requested; login
and crate ownership still belong to the owner. Do not send credentials in chat.

## Publish

A release's PR sets its version in `Cargo.toml` and `Cargo.lock` through the protected,
reviewed squash path, and refreshes the prices the binary bundles with
`just prices`, after running `token-max doctor` end to end on a real
host. Redeploy the site once the release is public if that PR changed
`site/`.

Dispatch **Release** on protected `main` with that exact version. Preflight
refuses 0.0.0, a prerelease (the release is marked latest, which unpinned crabx
and `cargo binstall` pick up), a mismatched version, a version
crates.io already has, a `v<version>` tag on another commit, and any
`token-max-v<version>` tag, which the pipeline would put the archives on
instead. Then, in order:

1. The complete Check workflow runs, and `check`, crabx's consumer dry run,
   builds every target from this commit as the pipeline will once the version
   is on crates.io. It uploads nothing.
2. `tag` tags the dispatched commit `v<version>`, so any pipeline run that
   finds the version once it is published, including one on a push or its
   schedule, puts the archives there rather than making
   `token-max-v<version>`.
3. `publish` runs `cargo publish --locked` from the restricted environment.
4. `binaries` creates the `v<version>` release on that tag, not yet latest,
   unless a pipeline run already did. It dispatches `binaries.yml` rather than
   waiting for its daily run. Before watching the run, it checks that GitHub
   lists it, retrying HTTP 404 for up to 12 attempts, five seconds apart. It
   marks the release latest once it has the six release archives (Linux musl,
   macOS, and Windows on `x86_64` and `aarch64`).

A failure before step 2 leaves nothing public, and one before step 3 only the
tag: a retry from another commit needs it deleted. crates.io cannot be undone,
so it goes after everything that can fail is checked. If the run lookup still
returns HTTP 404, check the pipeline run ID in the error. If you need to rerun
`binaries`, do so in the same Release run, since preflight refuses a new run
for a version crates.io has. Rerun a failed pipeline build in the pipeline's
run. A later pipeline run fills any archive still missing. Inspect the package
first with `cargo publish --locked --dry-run` and `cargo package --list`.

To check a change to the release itself, dispatch **Release** from its
branch with `dry-run` and the branch's `Cargo.toml` version (0.0.0 is
allowed). It runs `check` on the branch's commit; the jobs that publish only
run on `main` without `dry-run`.

After publication, run both installers through max.kixel.me from a clean home
without a Rust toolchain, with `CRABX_MINIMUM_RELEASE_AGE=0s` set for the
installers and for every check of the `token-max` they install, since the
unpinned launcher would otherwise wait a day for the new release and doesn't
keep the installer's environment, and check that each reports the new version;
`npx @kixel/crabx token-max@<version> --version`; and `cargo
binstall token-max` and `cargo install --locked token-max` from a clean
`CARGO_HOME`; verify help, version and a synthetic priced analysis for each.
Check that `/run.sh` and `/run.ps1` still serve the retirement stubs. A failed publish is a release failure, never permission to
publish an incomplete placeholder.

Sources checked 2026-11-08: [crates.io trusted publishing RFC 3691](https://rust-lang.github.io/rfcs/3691-trusted-publishing-cratesio.html),
[crates-io-auth-action](https://github.com/rust-lang/crates-io-auth-action), and
[GitHub environment protection](https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/manage-environments).
