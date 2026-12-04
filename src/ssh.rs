//! Audits of selected SSH destinations, each run by this build of `token-max` there.
//!
//! The coordinator runs `token-max doctor --ssh-scan`, or `token-max sessions --ssh-scan` for
//! session lines or `token-max audit --ssh-scan` for an audit's findings, on each destination through the local OpenSSH client, with its configuration,
//! authentication and host keys. The destination reads its own histories and settings, prices
//! them with the coordinator's catalog, and sends back only its printed report, its session
//! lines or its audit's ranked findings (see [`crate::wire`]); its scan never leaves it.
//! `token-max audit slice --ssh-scan` scans nothing and sends the transcript lines asked for,
//! which this host redacts.
//!
//! For a walk through a report's changes, the audit stays open: the destination keeps the
//! settings files it read, and this host sends it the person's answers and their confirm, so
//! each destination writes its own files with the same checks, locks and backups as this host.
//! `doctor`'s walk can go on to `vibes`' in the same audit, so the destination scans once.
//!
//! A destination without this build gets one first, when its platform matches this host's: a
//! copy of this binary, sent over SSH and cached there for later runs. Where no copy of it runs,
//! such as another platform or a Linux with an older glibc, an installed `token-max` that is this
//! build stands in, or else `crabx` fetches this version's attested release there. A stand-in
//! must match the analyzer fingerprint (see [`crate::build_info`]).

use std::io::{self, BufRead, BufReader, BufWriter, Read};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, mpsc};

use sha2::{Digest, Sha256};

use crate::audit::{Audit, Options, audit};
use crate::build_info::VERSION;
use crate::cli::{Printed, Render, Rendered, render};
use crate::discovery::{DiscoveryOptions, discover};
use crate::doctor::{
    Event, Failed, Offers, Owner, Plan, Style, Written, diffs, preview, write as write_plan,
};
use crate::model::{Location, Millis};
use crate::reader::{Reach, ScanOptions, scan};
use crate::repository::Filter;
use crate::safe::{FailureKind, ScanError, iso, terminal_text};
use crate::sessions::{self, export};
use crate::slice::{Line, Request as SliceRequest};
use crate::vibes::Item;
use crate::wire::{
    self, Answer, AuditFilter, Header, Job, Limit, Outcome, Paid, Request, Reviewed, Stream,
};

/// Reject a destination OpenSSH would read as an option or that cannot be printed whole.
pub fn destination(value: &str) -> Result<(), ScanError> {
    if value.is_empty()
        || value.starts_with('-')
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ScanError::new(
            "--ssh requires a destination such as host or user@host",
        ));
    }
    Ok(())
}

/// What installs `crabx` on a machine that has neither it nor `npx`.
pub const CRABX_INSTALL: &str =
    "curl --proto =https --tlsv1.2 -fsSL https://crabx.kixel.me/install.sh | sh";

/// How to put this build on a destination where nothing else gets it there.
fn install() -> String {
    match crate::build_info::REVISION {
        Some(revision) => format!(
            "install it there with `cargo install --locked --git https://github.com/kixel-ai/token-max --rev {revision}`; if that commit is not pushed, copy a checkout of it there and run `cargo install --locked --path .` from its root"
        ),
        None => "it was built without a clean git revision, so no command installs it there; run a clean checkout of a pushed commit, or a release".into(),
    }
}

/// The scripts run on the destination through its login shell, which may not be POSIX: only
/// `sh` reads them. Each starts by naming the
/// destination's platform as Rust's `std::env::consts` does, exiting 3 on any other, and its
/// cache directory, which holds only binaries these scripts put there. A relative
/// `XDG_CACHE_HOME` is ignored, as the XDG specification says, since it would name a directory
/// under whatever the login shell started in.
const PLATFORM: &str = r#"case "$(uname -s)" in Linux) os=linux ;; Darwin) os=macos ;; *) exit 3 ;; esac; case "$(uname -m)" in x86_64|amd64) arch=x86_64 ;; aarch64|arm64) arch=aarch64 ;; *) exit 3 ;; esac; case ${XDG_CACHE_HOME:-} in /*) cache=$XDG_CACHE_HOME ;; *) cache=$HOME/.cache ;; esac; cache=$cache/token-max/ssh; "#;

/// Finds this build on the destination and runs it, or says how to get it. Takes the
/// coordinator's OS, architecture, copy name, version and analyzer fingerprint, then
/// token-max's arguments.
///
/// Prints a `run` line naming what it execs, or `copy`, `nocrabx`, `oldlibc` or `none` and
/// exits, after a `rejected` line when the coordinator's copy is cached there but does not run.
/// A `pin-failed` line names the cache where the script could not prepare the launch link.
/// The path goes through `printf %s`, since dash's `echo` would act on a `\c` in it. On the
/// coordinator's platform its exact copy takes precedence, and asking for one is the first
/// answer when none is cached; one that is cached is run with `--version` first, each run, so a
/// cache shared between systems, or an upgrade there, decides by what runs where it is used.
/// The probe and the exec use a private hard link so a prune of the digest name does not
/// interrupt launch. The copy removes its link when it starts serving the audit.
/// When no copy runs, or on another platform, an installed `token-max` stands in: the first that
/// answers `--ssh-build` with this build's analyzer fingerprint. Next `crabx token-max@<version>`,
/// then `npx -y @kixel/crabx token-max@<version>`, which fetch this version's release into their
/// own cache, refusing one without a verified attestation, where it must answer the same. Each
/// rejected candidate produces a `skipped <fingerprint or ?> <what it ran>` line. With no match,
/// `nocrabx` says neither `crabx` nor `npx` is there, `oldlibc` that neither is and crabx could
/// not run there either, since a Linux copy that did not run points to a glibc older than crabx's
/// 2.28 or none, and `none` that one was and neither fetched this build.
///
/// Installed ones are searched on `PATH`, in `$CRABX_INSTALL_DIR`, then in the XDG and Cargo
/// bin directories. Only `PATH` is a colon-separated list, and only its absolute entries
/// count, since an empty or relative one names the directory the login shell started in; a
/// directory set in `$CRABX_INSTALL_DIR` is the person's own choice. The search finds `crabx` and
/// `npx` first, so a `token-max` that is the same file as a `crabx` is crabx's launcher, which
/// runs the release it saved without requiring an attestation, and is left to the pinned run. A
/// candidate reads no stdin, which the one that runs inherits.
/// Use `touch -c` on the hard link because GNU touch otherwise opens it for writing,
/// which can invalidate the executable's cached signature on macOS.
const RUN: &str = r#"
want=$5;
ver=token-max@$4;
probe() {
    label=$1;
    shift;
    got=$("$@" --ssh-build 2>/dev/null </dev/null);
    [ "$got" = "$want" ] && return 0;
    case $got in ""|*[!0-9a-f]*) got=? ;; esac;
    [ ${#got} -le 64 ] || got=?;
    printf "skipped %s %s" "$got" "$label";
    echo;
    return 1;
};
walk() {
    for dir in $PATH; do
        case $dir in /*) "$1" "$dir" && return 0 ;; esac;
    done;
    for dir in ${CRABX_INSTALL_DIR:+"$CRABX_INSTALL_DIR"} "$xdg_bin" "$HOME/.local/bin" "${CARGO_HOME:-$HOME/.cargo}/bin"; do
        "$1" "$dir" && return 0;
    done;
    return 1;
};
tools() {
    [ -z "$crab" ] && [ -x "$1/crabx" ] && crab=$1/crabx;
    [ -z "$npx" ] && [ -x "$1/npx" ] && npx=$1/npx;
    return 1;
};
build() {
    [ -x "$1/token-max" ] || return 1;
    [ "$1/token-max" -ef "$1/crabx" ] && return 1;
    [ -n "$crab" ] && [ "$1/token-max" -ef "$crab" ] && return 1;
    probe "$1/token-max" "$1/token-max" && bin=$1/token-max;
};
glibc() {
    lib=;
    for dir in $PATH; do
        case $dir in /*) if [ -x "$dir/getconf" ]; then lib=$("$dir/getconf" GNU_LIBC_VERSION 2>/dev/null </dev/null); break; fi ;; esac;
    done;
    lib=${lib#glibc };
    major=${lib%%.*};
    minor=${lib#*.};
    minor=${minor%%.*};
    case $major$minor in ""|*[!0-9]*) return 1 ;; esac;
    [ "$major" -gt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -ge 28 ]; };
};
bin=;
via=;
crab=;
npx=;
broken=0;
unset TOKEN_MAX_SSH_PIN;
if [ "$os $arch" = "$1 $2" ]; then
    own=$cache/$3;
    if [ ! -f "$own" ]; then echo copy; exit 0; fi;
    clean() { if [ -n "$dir" ]; then rm -f "$dir/token-max" && rmdir "$dir"; fi; };
    pin_failed() { clean; trap - EXIT; printf "pin-failed %s" "$cache"; echo; exit 1; };
    dir=$(mktemp -d "$cache/.run.XXXXXX") || pin_failed;
    pin=$dir/token-max;
    trap clean EXIT;
    if ! ln "$own" "$pin"; then
        if [ ! -f "$own" ]; then
            clean || pin_failed;
            trap - EXIT;
            echo copy;
            exit 0;
        fi;
        pin_failed;
    fi;
    touch -c -m "$pin" || pin_failed;
    if "$pin" --version >/dev/null 2>&1 </dev/null; then
        shift 5;
        printf "run %s" "$own";
        echo;
        TOKEN_MAX_SSH_PIN=1 exec "$pin" "$@";
    fi;
    clean || pin_failed;
    trap - EXIT;
    broken=1;
    echo rejected;
fi;
if [ -z "$bin" ]; then
    set -f;
    IFS=:;
    xdg_bin=${XDG_BIN_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/../bin};
    walk tools;
    walk build;
    if [ -z "$bin" ]; then
        if [ -n "$crab" ] && probe "$crab --require-attestation $ver" "$crab" --require-attestation "$ver"; then
            via=crab;
        elif [ -n "$npx" ] && probe "$npx -y @kixel/crabx --require-attestation $ver" "$npx" -y @kixel/crabx --require-attestation "$ver"; then
            via=npx;
        else
            verdict=none;
            if [ -z "$crab$npx" ]; then
                verdict=nocrabx;
                if [ "$broken" = 1 ] && [ "$os" = linux ]; then glibc || verdict=oldlibc; fi;
            fi;
            echo $verdict;
            exit 0;
        fi;
    fi;
    unset IFS;
    set +f;
fi;
shift 5;
case $via in
    crab) printf "run %s --require-attestation %s" "$crab" "$ver"; echo; exec "$crab" --require-attestation "$ver" "$@" ;;
    npx) printf "run %s -y @kixel/crabx --require-attestation %s" "$npx" "$ver"; echo; exec "$npx" -y @kixel/crabx --require-attestation "$ver" "$@" ;;
    *) printf "run %s" "$bin"; echo; exec "$bin" "$@" ;;
esac"#;

/// Picks a SHA-256 command for a copy, since Linux and macOS ship different ones.
const SUM: &str = r#"if command -v sha256sum >/dev/null; then sum=sha256sum; elif command -v shasum >/dev/null; then sum="shasum -a 256"; else exit 5; fi; mkdir -p "$cache" || exit 1; "#;

/// Caches the binary on stdin under the name `$1` once its SHA-256 is `$2`, then exits 4 when it
/// does not run there. A binary that does not run stays cached, so the run script finds it
/// there rather than being sent it again, and decides by running it each time, wherever the
/// cache is shared. Concurrent uploads publish the same verified bytes with atomic renames.
/// Probe the staged file before publishing it, so an interrupted upload cannot publish an
/// inode that is still being validated.
/// Check the age of digest names, abandoned uploads, and launch links so a name disappearing
/// during a scan is harmless. A missing find or a failed prune adds 10 or 11 respectively
/// to the copy's exit status, preserving whether the copy runs.
const COPY: &str = r#"
tmp=$(mktemp "$cache/.copy.XXXXXX") || exit 1;
clean() { rm -f "$tmp"; };
trap clean EXIT;
cat >"$tmp" || exit 1;
actual=$($sum <"$tmp") || exit 1;
[ "${actual%% *}" = "$2" ] || exit 6;
chmod 700 "$tmp" || exit 1;
status=0;
"$tmp" --version >/dev/null 2>&1 </dev/null || status=4;
own=$cache/$1;
[ ! -d "$own" ] && mv -f "$tmp" "$own" || exit 1;
command -v find >/dev/null || exit "$((status + 10))";
hex="[0123456789abcdef]";
hex=$hex$hex$hex$hex;
expire() {
    path=$1;
    shift;
    find "$path" -maxdepth 0 -mtime +30 "$@" || [ ! -e "$path" ];
};
for candidate in "$cache"/token-max-$hex$hex$hex$hex "$cache"/.copy.$3 "$cache"/.run.$3; do
    [ -e "$candidate" ] || continue;
    case ${candidate##*/} in
        .run.*) expire "$candidate" -type d -exec sh -c "$4" sh {} + ;;
        *) expire "$candidate" -type f -exec rm -f {} + ;;
    esac || exit "$((status + 11))";
done;
exit "$status""#;

/// Installs `crabx` for the destination's user with its own installer. The installer is
/// fetched whole before it runs, so a failed download runs nothing, and it installs only
/// `crabx`, not the crates a `$CRABX_INSTALL` in that shell would add.
const CRABX: &str = r#"command -v curl >/dev/null || exit 7; installer=$(curl --proto =https --tlsv1.2 -fsSL https://crabx.kixel.me/install.sh) || exit 8; unset CRABX_INSTALL; sh -c "$installer" </dev/null || exit 9"#;

/// The longest path Linux allows, and more than macOS does.
const PATH_MAX: u64 = 4096;

/// Exit statuses the scripts and OpenSSH report.
const UNSUPPORTED: i32 = 3;
const DOES_NOT_RUN: i32 = 4;
const NO_CHECKSUM: i32 = 5;
const MISMATCH: i32 = 6;
const NO_CURL: i32 = 7;
const NOT_FETCHED: i32 = 8;
const NOT_INSTALLED: i32 = 9;
const PRUNE_NO_FIND: i32 = 10;
const PRUNE_FAILED: i32 = 11;
const REJECTED_NO_FIND: i32 = DOES_NOT_RUN + PRUNE_NO_FIND;
const REJECTED_PRUNE_FAILED: i32 = DOES_NOT_RUN + PRUNE_FAILED;
const SSH_FAILED: i32 = 255;

/// The most a script's own output may be before this host stops reading it: login scripts
/// print a banner, and a destination may not be trustworthy.
const DRAIN: u64 = 64 * 1024;

/// This running binary as the run script caches it.
struct Binary {
    /// Its cache name, from its digest, so another build never runs in its place.
    name: String,
    sha256: String,
}

fn binary() -> Result<&'static Binary, ScanError> {
    static BINARY: OnceLock<Result<Binary, String>> = OnceLock::new();
    BINARY
        .get_or_init(|| {
            let bytes = std::env::current_exe()
                .and_then(std::fs::read)
                .map_err(|_| "cannot read this token-max binary to copy it".to_string())?;
            let sha256 = crate::safe::hex(&Sha256::digest(&bytes));
            Ok(Binary {
                name: format!("token-max-{}", &sha256[..16]),
                sha256,
            })
        })
        .as_ref()
        .map_err(|message| ScanError::new(message.clone()))
}

/// `script` run by the destination's `sh` with `args`.
fn remote(script: &str, args: &[&str]) -> String {
    // tcsh rejects quoted newlines and expands history even inside single quotes. Escape
    // each exclamation mark outside the surrounding quotes so every login shell passes it on.
    let escape = |text: &str| text.replace('\'', "'\\''").replace('!', "'\\!'");
    let script = format!("{PLATFORM}{script}").replace('\n', " ");
    let mut command = format!("sh -c '{}' sh", escape(&script));
    for arg in args {
        command.push_str(&format!(" '{}'", escape(arg)));
    }
    command
}

fn copy_command(name: &str, sha256: &str) -> String {
    // Give abandoned links a grace period based on the private directory's age. Its file
    // shares a timestamp with the digest name, which can already be old when it is linked.
    let suffix = "[0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ]".repeat(6);
    let prune_pins =
        r#"for dir do rm -f "$dir/token-max" && rmdir "$dir" || [ ! -d "$dir" ] || exit 1; done"#;
    remote(
        &format!("{SUM}{COPY}"),
        &[name, sha256, &suffix, prune_pins],
    )
}

/// What a destination scans for, which it must know before its job arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// A report or advice, with every settings file pretended away for `--defaults`.
    Report { defaults: bool, vibes: bool },
    /// Session lines.
    Sessions,
    /// An audit's findings.
    Audit,
    /// One transcript's lines, which scans nothing.
    Slice,
}

impl Scope {
    fn command(self) -> &'static str {
        match self {
            Scope::Report { vibes: false, .. } => "doctor",
            Scope::Report { vibes: true, .. } => "vibes",
            Scope::Sessions => "sessions",
            Scope::Audit => "audit",
            Scope::Slice => "audit slice",
        }
    }

    /// The transcripts the scan reads.
    pub fn reach(self) -> Reach {
        match self {
            Scope::Report { .. } => Reach::History,
            Scope::Sessions => Reach::Window,
            Scope::Audit => Reach::Replay,
            Scope::Slice => unreachable!("a slice scans nothing"),
        }
    }

    /// The most this host reads of the destination's stream: each value the audit reads,
    /// once, and a walk's two reviews and writes, `doctor`'s and then `vibes`'.
    fn stream(self) -> Limit {
        match self {
            Scope::Report { .. } => Limit::stream(&[
                Limit::HEADER,
                Limit::PROFILES,
                Limit::REPORT,
                Limit::PREVIEW,
                Limit::WROTE,
                Limit::ADVICE,
                Limit::PREVIEW,
                Limit::WROTE,
                Limit::END,
            ]),
            Scope::Sessions => Limit::stream(&[Limit::HEADER, Limit::SESSIONS, Limit::END]),
            Scope::Audit => Limit::stream(&[Limit::HEADER, Limit::AUDIT, Limit::END]),
            Scope::Slice => Limit::stream(&[Limit::HEADER, Limit::SLICE, Limit::END]),
        }
    }
}

fn run_command(binary: &Binary, since: Option<Millis>, scope: Scope) -> String {
    let since = since.map(iso);
    let command: &[&str] = match scope {
        Scope::Report { .. } => &["doctor"],
        Scope::Sessions => &["sessions"],
        Scope::Audit => &["audit"],
        Scope::Slice => &["audit", "slice"],
    };
    let mut args = vec![
        std::env::consts::OS,
        std::env::consts::ARCH,
        &binary.name,
        VERSION,
        crate::build_info::ANALYZER,
    ];
    args.extend(command);
    args.push("--ssh-scan");
    if let Some(since) = &since {
        args.extend(["--since", since]);
    }
    if matches!(scope, Scope::Report { defaults: true, .. }) {
        args.push("--defaults");
    }
    remote(RUN, &args)
}

/// Children still running, so cancellation can stop them; once cancelled, none may start.
struct Children {
    cancelled: bool,
    running: Vec<(u64, Child)>,
    next: u64,
}

static CHILDREN: Mutex<Children> = Mutex::new(Children {
    cancelled: false,
    running: Vec::new(),
    next: 0,
});

fn children() -> std::sync::MutexGuard<'static, Children> {
    CHILDREN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether [`cancel`] ran.
pub fn cancelled() -> bool {
    children().cancelled
}

/// Stop and reap every SSH audit, and refuse to start more.
pub fn cancel() {
    let mut children = children();
    children.cancelled = true;
    for (_, child) in &mut children.running {
        let _ = child.kill();
        let _ = child.wait();
    }
    children.running.clear();
}

/// What an audit waits for after the header, in whichever order it comes.
enum Step {
    /// This host's request, once it has prices.
    Request(Request),
    /// This host failed before sending a request.
    Cancelled,
    /// The destination's outcome, which may come before the request when it fails, and the
    /// stream it came on, which a walk goes on reading.
    Outcome(
        Result<Outcome, wire::Error>,
        Box<Stream<BufReader<ChildStdout>>>,
    ),
}

/// A running audit; dropping it kills the child unless [`Session::stop`] already reaped it.
struct Session {
    destination: String,
    id: u64,
    // The destination stops scanning when this closes, such as when this process exits.
    stdin: Option<ChildStdin>,
}

impl Session {
    /// Stop the child if it is still registered, and return how it exited.
    fn stop(&mut self, kill: bool) -> Option<ExitStatus> {
        let mut child = {
            let mut children = children();
            let index = children.running.iter().position(|(id, _)| *id == self.id)?;
            children.running.swap_remove(index).1
        };
        if kill {
            let _ = child.kill();
        }
        let status = child.wait().ok();
        // Closed only now: the destination treats a closed stdin as cancellation.
        self.stdin = None;
        status
    }

    fn fail(&mut self, kill: bool, message: impl FnOnce(Option<i32>) -> String) -> ScanError {
        let status = self.stop(kill).and_then(|s| s.code());
        ScanError::new(format!("{}: {}", self.destination, message(status)))
    }

    /// Attribute a failed command locally and render only its known category, followed by
    /// what `doing` it cut short when that names the step.
    fn remote_error(&mut self, scope: Scope, kind: FailureKind, doing: Option<&str>) -> ScanError {
        self.fail(true, |_| {
            let mut message = format!("token-max {} failed there", scope.command());
            if let Some(detail) = kind.description() {
                message.push_str(": ");
                message.push_str(detail);
            }
            if let Some(doing) = doing {
                message.push(' ');
                message.push_str(doing);
            }
            message
        })
    }

    /// The destination sent a result other than the one requested, which `doing` cut short
    /// when it names the step.
    fn wrong_result(&mut self, doing: Option<&str>) -> ScanError {
        self.fail(true, |_| match doing {
            Some(doing) => format!("token-max sent a different result than requested {doing}"),
            None => "token-max sent a different result than requested".into(),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop(true);
    }
}

/// What a host sent back for its [`Job`].
pub enum Reply {
    /// This host's own report, which no destination sends.
    Here(Box<Rendered>),
    /// A destination's report.
    Report(Printed),
    /// A report for a walk, with the changes the destination offers and its open audit.
    Walk {
        printed: Printed,
        offers: Box<Offers>,
        remote: Remote,
    },
    /// A destination's advice for `vibes`.
    Vibes(Advice),
    /// Its sessions, ordered by first request, each without a host.
    Sessions(Vec<sessions::Session>),
    /// Its audit's findings, each pointer without a host.
    Audit(Box<Audit>),
}

/// What `vibes` has on a destination.
pub struct Advice {
    pub items: Vec<Item>,
    /// The destination's home directory, which its files are named from.
    pub home: Option<String>,
    /// The changes the items name and the destination's open audit, for a walk.
    pub walk: Option<(Box<Offers>, Remote)>,
}

/// Start `command` on `destination` with `stdin`, registered so cancellation can stop it.
fn spawn(
    destination: &str,
    command: String,
    stdin: Stdio,
) -> Result<(Session, BufReader<ChildStdout>), ScanError> {
    let mut ssh = Command::new("ssh");
    ssh.args(["-T", "-x", "-a"])
        .args(["-o", "BatchMode=yes"])
        .args(["-o", "ClearAllForwardings=yes"])
        .args(["-o", "PermitLocalCommand=no"])
        .args(["-o", "RemoteCommand=none"])
        // The destination reads a closed stdin as cancellation, so keep it open.
        .args(["-o", "StdinNull=no"])
        .args(["-o", "ForkAfterAuthentication=no"])
        // A persisted control master would hold the stream open after the audit ends.
        .args(["-o", "ControlPersist=no"])
        // A destination that stalls, or whose connection drops without closing, fails the run
        // rather than hanging it.
        .args(["-o", "ConnectTimeout=30"])
        .args(["-o", "ServerAliveInterval=15"])
        .args(["-o", "ServerAliveCountMax=4"])
        .arg("--")
        .arg(destination)
        .arg(command)
        .stdin(stdin)
        .stdout(Stdio::piped())
        // Login scripts may print anything; failures are reported from exit statuses.
        .stderr(Stdio::null());
    // In its own process group, so the terminal's Ctrl-C reaches only this process, which
    // decides what each client stops: every one before the confirm, and after it only a
    // destination's write it stops waiting for. Batch mode never reads the terminal.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut ssh, 0);
    // Windows' CREATE_NEW_PROCESS_GROUP, which also ignores Ctrl-C in the new group.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut ssh, 0x0000_0200);
    let mut children = children();
    if children.cancelled {
        return Err(ScanError::new("cancelled; no report produced"));
    }
    let mut child = ssh
        .spawn()
        .map_err(|_| ScanError::new("cannot run ssh; SSH audits need an OpenSSH client"))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().expect("piped stdout");
    children.next += 1;
    let id = children.next;
    children.running.push((id, child));
    Ok((
        Session {
            destination: destination.to_string(),
            id,
            stdin,
        },
        BufReader::new(stdout),
    ))
}

/// How the run script answered.
enum Found {
    /// What the script runs, as it names it there.
    Run(String),
    /// This host's binary is to be copied there.
    Copy,
    /// The cache directory where the script could not pin the copy.
    PinFailed(String),
    /// Neither `crabx` nor `npx` is there to fetch this build.
    NoCrabx,
    /// The same, and crabx could not run there if it were: the copy of this build that did not
    /// run points to a glibc older than crabx's, or none.
    OldLibc,
    /// No binary there is this build, and `crabx` or `npx` fetched another.
    Nothing,
}

/// Whether this host's copy of its binary has reached the destination.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Copied {
    Untried,
    /// Cached there, so the script finding no copy would mean the cache does not keep it.
    Put,
    /// Cached there, but it does not run.
    Rejected,
}

/// A binary on the destination that did not match this build.
struct Skipped {
    /// The analyzer fingerprint it answered, or `?` for none that is one.
    build: String,
    /// What the script ran to ask, such as a path or `crabx` with this version.
    path: String,
}

/// The most skipped binaries this host reads of one destination: a `token-max` on each
/// directory of its `PATH` that holds one, and what fetches one.
const MAX_SKIPPED: usize = 32;

/// Read the run script's lines up to its verdict, each at most a word, a fingerprint and a path
/// as long as Linux and macOS allow, with what it runs there, and at most [`MAX_SKIPPED`] before it, so a destination
/// cannot make this host hold more. An error says whether stdout was empty, as it is when `ssh`
/// or the script failed.
fn found(stdout: &mut BufReader<ChildStdout>) -> Result<(Found, Vec<Skipped>, bool), bool> {
    let mut skipped: Vec<Skipped> = vec![];
    let mut rejected = false;
    // The `rejected` line comes before the rest, and is no skipped binary.
    for lines in 0..=MAX_SKIPPED + 1 {
        let mut line = String::new();
        match stdout.take(PATH_MAX + 160).read_line(&mut line) {
            Ok(0) => return Err(lines == 0),
            Ok(_) => {}
            Err(_) => return Err(false),
        }
        let line = line.strip_suffix('\n').ok_or(false)?;
        if line == "rejected" {
            rejected = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("skipped ") {
            let (build, path) = rest.split_once(' ').ok_or(false)?;
            // The same binary is found again by a repeated `PATH` entry.
            if !path.is_empty() && !skipped.iter().any(|seen| seen.path == path) {
                skipped.push(Skipped {
                    build: build.to_string(),
                    path: path.to_string(),
                });
            }
            continue;
        }
        let found = match line {
            "copy" => Some(Found::Copy),
            "nocrabx" => Some(Found::NoCrabx),
            "oldlibc" => Some(Found::OldLibc),
            "none" => Some(Found::Nothing),
            other if other.starts_with("run ") && other.len() > 4 => {
                Some(Found::Run(other[4..].to_string()))
            }
            other if other.starts_with("pin-failed ") && other.len() > 11 => {
                Some(Found::PinFailed(other[11..].to_string()))
            }
            _ => None,
        };
        return found.map(|found| (found, skipped, rejected)).ok_or(false);
    }
    Err(false)
}

fn connection_failed(destination: &str) -> String {
    format!("SSH connection failed; check that `ssh {destination} true` works without a prompt")
}

/// Run `command` on the destination with `stdin` and return its exit status. Nothing it
/// prints is kept, and it is read to the end, rather than waited for, so cancellation can stop
/// it; more than [`DRAIN`] fails the run.
fn execute(destination: &str, command: String, stdin: Stdio) -> Result<Option<i32>, ScanError> {
    let (mut session, mut stdout) = spawn(destination, command, stdin)?;
    match io::copy(&mut (&mut stdout).take(DRAIN + 1), &mut io::sink()) {
        Ok(read) if read > DRAIN => Err(session.fail(true, |_| {
            format!("a script there printed more than {DRAIN} bytes")
        })),
        _ => Ok(session.stop(false).and_then(|s| s.code())),
    }
}

const COPY_REJECTED: &str = "a copy of this token-max does not run there";

/// Send this binary to the destination's cache. A copy that does not run there, such as on an
/// older glibc, is [`Copied::Rejected`], which `crabx` can fetch a build for.
fn copy(destination: &str) -> Result<(Copied, Option<&'static str>), ScanError> {
    let binary = binary()?;
    let file = std::env::current_exe()
        .and_then(std::fs::File::open)
        .map_err(|_| ScanError::new("cannot read this token-max binary to copy it"))?;
    let command = copy_command(&binary.name, &binary.sha256);
    let missing = Some("find is unavailable on the destination");
    let failed = Some("could not check or remove expired entries on the destination");
    let message = match execute(destination, command, Stdio::from(file))? {
        Some(0) => return Ok((Copied::Put, None)),
        Some(DOES_NOT_RUN) => return Ok((Copied::Rejected, None)),
        Some(PRUNE_NO_FIND) => return Ok((Copied::Put, missing)),
        Some(PRUNE_FAILED) => return Ok((Copied::Put, failed)),
        Some(REJECTED_NO_FIND) => return Ok((Copied::Rejected, missing)),
        Some(REJECTED_PRUNE_FAILED) => return Ok((Copied::Rejected, failed)),
        Some(SSH_FAILED) => connection_failed(destination),
        Some(NO_CHECKSUM) => "needs sha256sum or shasum to check this token-max".to_string(),
        Some(MISMATCH) => "the copy of this token-max arrived damaged".to_string(),
        status => format!("could not put this token-max there ({})", exit(status)),
    };
    Err(ScanError::new(format!("{destination}: {message}")))
}

/// Install `crabx` on the destination, once its user agreed.
fn install_crabx(destination: &str) -> Result<(), ScanError> {
    let message = match execute(destination, remote(CRABX, &[]), Stdio::null())? {
        Some(0) => return Ok(()),
        Some(SSH_FAILED) => connection_failed(destination),
        Some(NO_CURL) => "needs curl to install crabx".to_string(),
        Some(NOT_FETCHED) => "could not download crabx's installer".to_string(),
        Some(NOT_INSTALLED) => {
            format!("crabx's installer failed there; `{CRABX_INSTALL}` shows why")
        }
        status => format!("could not install crabx there ({})", exit(status)),
    };
    Err(ScanError::new(format!("{destination}: {message}")))
}

/// A destination running this build's audit, before it scans: for a report, waiting for how
/// its Claude profiles pay.
pub struct Connected {
    session: Session,
    stream: Stream<BufReader<ChildStdout>>,
    since: Option<Millis>,
    scope: Scope,
    profiles: Option<Profiles>,
    /// A reason the destination could not prune its cache while uploading this build.
    pub(crate) prune_warning: Option<&'static str>,
}

/// A report destination's Claude profiles whose billing picks their main TTL's default.
#[derive(Clone, Debug)]
pub struct Profiles {
    /// Its home directory, which its roots are shown from as `~`.
    pub home: Option<String>,
    /// Each profile's root, as that host names it; [`Connected::audit`] answers by these.
    pub roots: Vec<String>,
}

/// Whether the run script started a matching build in place of this exact binary.
fn stand_in(ran: &str, binary: &Binary) -> bool {
    !ran.ends_with(&format!("/{}", binary.name))
}

/// The way out of a destination whose Linux copy did not run, when crabx cannot help.
fn static_build(copied: Copied) -> &'static str {
    match copied {
        Copied::Rejected if cfg!(target_os = "linux") => {
            "a statically linked (musl) build of token-max run here would copy there and run, or "
        }
        _ => "",
    }
}

/// What fetches this build on a destination where no binary is it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fetch {
    /// `crabx` or `npx` is there and fetched another build.
    Fetched,
    /// Neither is there, and crabx could be installed.
    Missing,
    /// Neither is there, and crabx could not run: it needs glibc 2.28 or later.
    Unusable,
}

/// The failure when no binary there is this build, naming each that was skipped and why, and
/// the commands that get one there. A copy that did not run on Linux points to a glibc older
/// than crabx's, or none, where a statically linked build run here, which copies there and
/// runs, or this build installed there, are the ways out.
fn no_match(skipped: &[Skipped], copied: Copied, fetch: Fetch) -> String {
    let rejected = match copied {
        Copied::Rejected => format!("{COPY_REJECTED}, and "),
        Copied::Untried | Copied::Put => String::new(),
    };
    let static_build = static_build(copied);
    let how = match fetch {
        Fetch::Fetched => format!("{static_build}{}", install()),
        Fetch::Missing => format!(
            "neither crabx nor npx is there to fetch it; install crabx there with `{CRABX_INSTALL}` or `cargo install crabx`, or {static_build}{}",
            install()
        ),
        Fetch::Unusable => format!(
            "neither crabx nor npx is there to fetch it, and crabx needs glibc 2.28 or later, which that system lacks or does not report; {static_build}{}",
            install()
        ),
    };
    format!(
        "{rejected}no token-max there is this build {}{}; {how}",
        crate::build_info::ANALYZER,
        skipped_note(skipped),
    )
}

/// ` (skipped <path>: <the build it reported>, ...)`, or nothing when none was skipped.
fn skipped_note(skipped: &[Skipped]) -> String {
    let list: Vec<String> = skipped
        .iter()
        .map(|skip| {
            let build = match skip.build.as_str() {
                "?" => "it did not report its build".to_string(),
                build => format!("build {}", terminal_text(build)),
            };
            format!("{}: {build}", terminal_text(&skip.path))
        })
        .collect();
    if list.is_empty() {
        String::new()
    } else {
        format!(" (skipped {})", list.join(", "))
    }
}

/// Asks this host's person whether to install `crabx` on a destination, or fails when they
/// cannot be asked.
pub type Consent<'a> = &'a dyn Fn() -> Result<bool, ScanError>;

/// Start this build of `token-max` on `destination`, putting it there first if needed, and
/// read its header and, for a report, the profiles it asks about, failing on any error there.
///
/// Where no copy of this binary runs and no installed one is this build, `crabx` or `npx`
/// fetches this version's release there. With neither, `consent` asks whether to install
/// `crabx` first; without it the run fails naming the commands that do.
pub fn connect(
    destination: &str,
    since: Option<Millis>,
    scope: Scope,
    consent: Option<Consent<'_>>,
) -> Result<Connected, ScanError> {
    let binary = binary()?;
    let mut copied = Copied::Untried;
    let mut prune_warning = None;
    let mut installed = false;
    let (mut session, stdout, ran) = loop {
        let command = run_command(binary, since, scope);
        let (mut session, mut stdout) = spawn(destination, command, Stdio::piped())?;
        let (found, skipped, remembered) = match found(&mut stdout) {
            Ok(found) => found,
            // Anything but an empty stdout is not the script, which may never end.
            Err(empty) => {
                return Err(session.fail(!empty, |status| match status {
                    Some(SSH_FAILED) => connection_failed(destination),
                    Some(UNSUPPORTED) => {
                        "unsupported platform; SSH audits support Linux and macOS destinations on x86_64 or arm64".into()
                    }
                    status => format!("could not look for token-max there ({})", exit(status)),
                }));
            }
        };
        if remembered {
            copied = Copied::Rejected;
        }
        match found {
            Found::Run(ran) => break (session, stdout, ran),
            Found::Copy if copied == Copied::Untried => {
                session.stop(true);
                (copied, prune_warning) = copy(destination)?;
            }
            Found::PinFailed(cache) => {
                return Err(session.fail(true, |_| {
                    format!(
                        "cannot pin token-max in the SSH cache at {}; the directory must be writable and support hard links",
                        terminal_text(&cache)
                    )
                }));
            }
            // Only once: a binary just put there that the script still cannot find means the
            // cache does not keep it.
            Found::Copy => {
                return Err(session.fail(true, |_| {
                    "token-max was put in its cache there but the cache did not keep it; check that its directory there, under $XDG_CACHE_HOME or ~/.cache, stays the same between sessions".into()
                }));
            }
            // A release that still is not this build, since this one may be a development
            // build of the same version.
            Found::Nothing => {
                return Err(session.fail(true, |_| no_match(&skipped, copied, Fetch::Fetched)));
            }
            Found::OldLibc => {
                return Err(session.fail(true, |_| no_match(&skipped, copied, Fetch::Unusable)));
            }
            Found::NoCrabx => {
                session.stop(true);
                if installed {
                    return Err(ScanError::new(format!(
                        "{destination}: crabx was installed but is not in ~/.local/bin or $CRABX_INSTALL_DIR there; {}",
                        no_match(&skipped, copied, Fetch::Missing)
                    )));
                }
                let accepted = match consent {
                    Some(ask) => ask()?,
                    None => false,
                };
                if !accepted {
                    return Err(ScanError::new(format!(
                        "{destination}: {}",
                        no_match(&skipped, copied, Fetch::Missing)
                    )));
                }
                install_crabx(destination).map_err(|mut error| {
                    error
                        .message
                        .push_str(&format!("; {}{}", static_build(copied), install()));
                    error
                })?;
                installed = true;
            }
        }
    };
    let mut stream = Stream::new(stdout, scope.stream());
    let header = match stream.value::<Header>(Limit::HEADER) {
        Ok(header) => header,
        Err(error) => {
            // Anything but an empty stdout is not a token-max stream, which may never end.
            return Err(
                session.fail(!error.is_eof(), |status| match (status, &error) {
                    (Some(SSH_FAILED), _) => connection_failed(destination),
                    (_, wire::Error::Exceeded(_)) => invalid_stream(&error, status, None),
                    // A stand-in that exits before its header is a build that does not know
                    // this job, such as one from before `--ssh-scan`.
                    (status, _) if stand_in(&ran, binary) => format!(
                        "the token-max {VERSION} there, {}, exited ({}) before it started an SSH audit, so it is not this build {}; {}",
                        terminal_text(&ran),
                        exit(status),
                        crate::build_info::ANALYZER,
                        install()
                    ),
                    (status, _) => format!(
                        "token-max there did not start an SSH audit ({})",
                        exit(status)
                    ),
                }),
            );
        }
    };
    let local = wire::IDENTITY;
    if header.token_max_scan != local {
        let remote = terminal_text(&header.token_max_scan);
        let ran = terminal_text(&ran);
        // The script has already matched what stands in, so this is the last guard: a stream
        // of another build from the one it fingerprinted.
        return Err(session.fail(true, |_| {
            format!(
                "the token-max {VERSION} there, {ran}, is build {remote}, not this build {local}; {}",
                install()
            )
        }));
    }
    let profiles = match scope {
        Scope::Report { .. } => match stream.value::<Outcome>(Limit::PROFILES) {
            Ok(Outcome::Profiles { home, roots }) => Some(Profiles { home, roots }),
            Ok(Outcome::Error(failed)) => {
                return Err(session.remote_error(scope, failed.kind, None));
            }
            Ok(_) => return Err(session.wrong_result(None)),
            Err(error) => {
                return Err(session.fail(true, |status| match status {
                    Some(SSH_FAILED) => "SSH connection lost during the audit".into(),
                    _ => invalid_stream(&error, status, None),
                }));
            }
        },
        Scope::Sessions | Scope::Audit | Scope::Slice => None,
    };
    Ok(Connected {
        session,
        stream,
        since,
        scope,
        profiles,
        prune_warning,
    })
}

impl Connected {
    /// For a report, the profiles the destination asks about; it scans once
    /// [`Connected::audit`] sends their answers.
    pub fn profiles(&self) -> Option<&Profiles> {
        self.profiles.as_ref()
    }

    /// Send a report's `paid` answers, by the roots [`Connected::profiles`] lists, so the
    /// destination scans; once `request` delivers the catalog and job, it analyzes and sends
    /// back what the job asks for. A destination that fails first is reported at once,
    /// without waiting for the request.
    pub fn audit(self, paid: Paid, request: mpsc::Receiver<Request>) -> Result<Reply, ScanError> {
        let Connected {
            mut session,
            mut stream,
            since,
            scope,
            profiles,
            ..
        } = self;
        if profiles.is_some()
            && let Some(stdin) = session.stdin.as_mut()
        {
            // A destination that already failed has stopped reading; its outcome says why.
            let _ = wire::write(&mut BufWriter::new(stdin), &paid);
        }
        // The destination may fail before this host has prices to send, so its outcome is read
        // while the request is still pending.
        let (steps, arrived) = mpsc::channel();
        let forward = steps.clone();
        std::thread::spawn(move || {
            // Dropped without a request when this host fails first, and then stops every destination.
            let _ = forward.send(request.recv().map_or(Step::Cancelled, Step::Request));
        });
        let limit = match scope {
            Scope::Report { .. } => Limit::REPORT,
            Scope::Sessions => Limit::SESSIONS,
            Scope::Audit => Limit::AUDIT,
            Scope::Slice => unreachable!("a slice is read by slice()"),
        };
        std::thread::spawn(move || {
            let outcome = stream.value(limit);
            let _ = steps.send(Step::Outcome(outcome, Box::new(stream)));
        });
        let mut requested = None;
        let (outcome, mut stream) = loop {
            match arrived.recv() {
                Ok(Step::Request(request)) => {
                    if let Some(stdin) = session.stdin.as_mut() {
                        // A destination that already failed has stopped reading; its outcome says why.
                        let _ = wire::write(&mut BufWriter::new(stdin), &request);
                    }
                    requested = Some(request.job);
                }
                Ok(Step::Outcome(outcome, stream)) => break (outcome, stream),
                Ok(Step::Cancelled) | Err(_) => {
                    return Err(ScanError::new("cancelled; no report produced"));
                }
            }
        };
        let invalid = |session: &mut Session, error: wire::Error| {
            session.fail(true, |status| match status {
                Some(SSH_FAILED) => "SSH connection lost during the audit".into(),
                _ => invalid_stream(&error, status, None),
            })
        };
        // The window scanned, the reply, the offers of a walk, and whether it is `vibes`' advice.
        let (scanned, reply, offers, vibes) = match outcome {
            Ok(Outcome::Report {
                since,
                listing,
                change,
                totals,
                offers,
                vibes,
            }) => (
                since,
                Reply::Report(Printed {
                    listing,
                    change,
                    totals,
                    vibes,
                }),
                offers,
                false,
            ),
            Ok(Outcome::Vibes {
                since,
                items,
                home,
                offers,
            }) => {
                let advice = Advice {
                    items,
                    home,
                    walk: None,
                };
                (since, Reply::Vibes(advice), offers, true)
            }
            Ok(Outcome::Sessions { since, sessions }) => {
                (since, Reply::Sessions(sessions), None, false)
            }
            Ok(Outcome::Audit { since, audit }) => (since, Reply::Audit(audit), None, false),
            Ok(
                Outcome::Profiles { .. }
                | Outcome::Reviewed(_)
                | Outcome::Wrote { .. }
                | Outcome::Slice { .. },
            ) => {
                return Err(session.wrong_result(None));
            }
            Ok(Outcome::Error(failed)) => {
                return Err(session.remote_error(scope, failed.kind, None));
            }
            Err(error) => return Err(invalid(&mut session, error)),
        };
        if scanned != since {
            return Err(session.fail(true, |_| {
                "token-max scanned a different window than requested".into()
            }));
        }
        match (requested, &reply, offers) {
            (None, _, _) => {
                return Err(session.fail(true, |_| {
                    "token-max sent its result before its request".into()
                }));
            }
            (
                Some(Job::Report {
                    walk: true,
                    vibes: asked,
                    ..
                }),
                Reply::Report(_) | Reply::Vibes(_),
                Some(offers),
            ) if asked == vibes => {
                if let Err(error) = offers.check() {
                    return Err(session.fail(true, |_| format!("token-max there {error}")));
                }
                let remote = Remote {
                    since,
                    scope,
                    wrote: false,
                    session,
                    stream,
                };
                return Ok(match reply {
                    Reply::Report(printed) => Reply::Walk {
                        printed,
                        offers,
                        remote,
                    },
                    Reply::Vibes(mut advice) => {
                        advice.walk = Some((offers, remote));
                        Reply::Vibes(advice)
                    }
                    _ => unreachable!("matched a report or advice"),
                });
            }
            (Some(Job::Sessions { limit, harness, .. }), Reply::Sessions(sessions), None) => {
                if limit.is_some_and(|limit| sessions.len() > limit)
                    || harness
                        .is_some_and(|harness| sessions.iter().any(|row| row.harness != harness))
                {
                    return Err(session.fail(true, |_| {
                        "token-max there sent sessions outside the requested selection".into()
                    }));
                }
            }
            (Some(Job::Audit { limit: entries, .. }), Reply::Audit(audit), None) => {
                if !audit.within(entries) {
                    return Err(session.fail(true, |_| {
                        format!("token-max there sent a list longer than the {entries} entries asked for")
                    }));
                }
            }
            (
                Some(Job::Report {
                    walk: false,
                    vibes: asked,
                    ..
                }),
                Reply::Report(_) | Reply::Vibes(_),
                None,
            ) if asked == vibes => {}
            _ => return Err(session.wrong_result(None)),
        }
        if let Err(error) = stream.end() {
            return Err(invalid(&mut session, error));
        }
        let status = session.stop(false).and_then(|s| s.code());
        if status != Some(0) {
            return Err(ScanError::new(format!(
                "{}: token-max failed after sending its result ({})",
                session.destination,
                exit(status)
            )));
        }
        Ok(reply)
    }
}

/// Read `request`'s lines on `destination`, which its own discovery confines as this host's
/// does and redacts, checking that each is one requested and redacting it again, whatever
/// the destination sent, with why it could not prune its SSH cache, if it couldn't.
pub fn slice(
    destination: &str,
    request: &SliceRequest,
) -> Result<(Vec<Line>, Option<&'static str>), ScanError> {
    let Connected {
        mut session,
        mut stream,
        prune_warning,
        ..
    } = connect(destination, None, Scope::Slice, None)?;
    if let Some(stdin) = session.stdin.as_mut() {
        // A destination that already failed has stopped reading; its outcome says why.
        let _ = wire::write(&mut BufWriter::new(stdin), request);
    }
    let invalid = |session: &mut Session, error: wire::Error| {
        session.fail(true, |status| match status {
            Some(SSH_FAILED) => "SSH connection lost during the slice".into(),
            _ => invalid_stream(&error, status, None),
        })
    };
    let lines = match stream.value::<Outcome>(Limit::SLICE) {
        Ok(Outcome::Slice { lines }) => lines,
        Ok(Outcome::Error(failed)) => {
            const MAX_PATH_BYTES: usize = 1024;
            let mut error = session.remote_error(Scope::Slice, failed.kind, None);
            let names_file = matches!(
                failed.kind,
                FailureKind::NotTranscript
                    | FailureKind::UnreadableTranscript
                    | FailureKind::ChangedTranscript
                    | FailureKind::PastEnd
            );
            // The request names the file, but the failure establishes no line within it.
            if names_file && request.file.len() <= MAX_PATH_BYTES {
                error.location = Some(Location {
                    file: request.file.as_str().into(),
                    line: 0,
                });
            }
            return Err(error);
        }
        Ok(_) => return Err(session.wrong_result(None)),
        Err(error) => return Err(invalid(&mut session, error)),
    };
    if let Err(problem) = crate::slice::check(request, &lines) {
        return Err(session.fail(true, |_| format!("token-max there {problem}")));
    }
    let lines: Vec<Line> = lines
        .into_iter()
        .map(|line| Line {
            line: line.line,
            record: crate::slice::again(line.record),
        })
        .collect();
    if let Err(error) = stream.end() {
        return Err(invalid(&mut session, error));
    }
    let status = session.stop(false).and_then(|s| s.code());
    if status != Some(0) {
        return Err(ScanError::new(format!(
            "{}: token-max failed after sending its lines ({})",
            session.destination,
            exit(status)
        )));
    }
    Ok((lines, prune_warning))
}

/// Run as a slice's SSH destination: read the coordinator's request, then send the lines this
/// host's discovery allows, redacted, or why not, returning the exit code.
pub fn serve_slice() -> u8 {
    let pin = release_pin();
    let mut stdout = BufWriter::new(io::stdout().lock());
    let header = Header {
        token_max_scan: wire::IDENTITY.to_owned(),
    };
    if wire::write(&mut stdout, &header).is_err() {
        return 2;
    }
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        pin.map_err(|_| ssh_error(FailureKind::CacheLink))?;
        let mut stdin = BufReader::new(io::stdin());
        let Ok(request) = Stream::new(&mut stdin, Limit::NONE).value::<SliceRequest>(Limit::NONE)
        else {
            // Not this build's coordinator, or it is gone.
            std::process::exit(2);
        };
        let mut discovery =
            DiscoveryOptions::host().map_err(|error| error.with_kind(FailureKind::Discovery))?;
        // A slice reads the transcripts the audit points at, Claude Code's and Codex's.
        discovery.unreplayed = false;
        let profiles =
            discover(&discovery).map_err(|error| error.with_kind(FailureKind::Discovery))?;
        crate::slice::read(&profiles, &request)
    }))
    .unwrap_or_else(|_| Err(ssh_error(FailureKind::Analysis)));
    let outcome = match result {
        Ok(lines) => Outcome::Slice { lines },
        Err(error) => Outcome::Error(error.into()),
    };
    let failed = matches!(outcome, Outcome::Error(_));
    if wire::write(&mut stdout, &outcome).is_err() || failed {
        return 2;
    }
    0
}

/// A destination's audit kept open for this host's walk through its changes.
pub struct Remote {
    /// The window the audit was asked for, which every result of its scan names.
    since: Option<Millis>,
    scope: Scope,
    /// Whether it was asked to write, so a later failure doesn't say nothing changed there.
    wrote: bool,
    session: Session,
    stream: Box<Stream<BufReader<ChildStdout>>>,
}

impl Remote {
    /// Send `answer` and read the destination's reply to it, failing with what `doing` was
    /// cut short when the stream breaks, or with the destination's own failure.
    fn exchange(
        &mut self,
        answer: &Answer,
        limit: Limit,
        doing: &str,
    ) -> Result<Outcome, ScanError> {
        match self.reply(answer, limit, doing)? {
            Outcome::Error(failed) => {
                Err(self
                    .session
                    .remote_error(self.scope, failed.kind, Some(doing)))
            }
            outcome => Ok(outcome),
        }
    }

    /// Send `answer` and read the destination's reply to it, its failure included, failing
    /// with what `doing` was cut short when the stream breaks.
    fn reply(&mut self, answer: &Answer, limit: Limit, doing: &str) -> Result<Outcome, ScanError> {
        let sent = self
            .session
            .stdin
            .as_mut()
            .map(|stdin| wire::write(&mut BufWriter::new(stdin), answer));
        let outcome = match sent {
            Some(Ok(())) => self.stream.value(limit),
            _ => {
                return Err(self
                    .session
                    .fail(true, |_| format!("SSH connection lost {doing}")));
            }
        };
        match outcome {
            Ok(outcome) => Ok(outcome),
            // Cancelled from the terminal, which stopped this client.
            Err(_) if cancelled() => Err(self.session.fail(true, |_| format!("cancelled {doing}"))),
            Err(error) if error.is_eof() || error.is_io() => Err(self
                .session
                .fail(true, |_| format!("SSH connection lost {doing}"))),
            Err(error) => Err(self
                .session
                .fail(true, |status| invalid_stream(&error, status, Some(doing)))),
        }
    }

    /// The destination's preview of each file the walk's `events` would write, with its file
    /// and change counts, once it checked them against its files; nothing is written there yet.
    pub fn review(&mut self, events: &[Event]) -> Result<Reviewed, ScanError> {
        let answer = Answer::Review {
            events: events.to_vec(),
        };
        let doing = match self.wrote {
            true => "during the walk; no further settings were changed there",
            false => "during the walk; no settings were changed there",
        };
        match self.exchange(&answer, Limit::PREVIEW, doing)? {
            Outcome::Reviewed(reviewed) => Ok(reviewed),
            _ => Err(self.session.wrong_result(None)),
        }
    }

    /// The destination's diff of each file `events` would change, for `doctor --diff`, once
    /// it checked them against its files; nothing is written there.
    pub fn diff(&mut self, events: &[Event]) -> Result<String, ScanError> {
        let answer = Answer::Diff {
            events: events.to_vec(),
        };
        let doing = "before its diffs arrived; no settings were changed there";
        match self.exchange(&answer, Limit::PREVIEW, doing)? {
            Outcome::Reviewed(reviewed) => Ok(reviewed.preview),
            _ => Err(self.session.wrong_result(None)),
        }
    }

    /// Write the reviewed changes there, returning each file it reported written. A failure
    /// the destination reports names what it wrote first; one whose reply was lost or wrong
    /// may have made any change. The audit stays open for [`Remote::vibes`] or [`Remote::end`].
    pub fn write(&mut self) -> Result<Vec<Written>, Failed> {
        self.wrote = true;
        match self.reply(&Answer::Write, Limit::WROTE, WRITING) {
            Ok(Outcome::Wrote { written }) => Ok(written),
            Ok(Outcome::Error(failed)) => Err(Failed {
                error: self.session.remote_error(self.scope, failed.kind, None),
                written: failed.written,
                targets: failed.targets,
            }),
            Ok(_) => Err(Failed::unknown(self.session.wrong_result(Some(WRITING)))),
            Err(error) => Err(Failed::unknown(error)),
        }
    }

    /// What `vibes` has there after `doctor`'s walk, from the same scan: its advice, and the
    /// changes it offers against its files as they are now.
    pub fn vibes(&mut self) -> Result<(Vec<Item>, Box<Offers>), ScanError> {
        let doing = "before its advice arrived; no further settings were changed there";
        match self.exchange(&Answer::Vibes, Limit::ADVICE, doing)? {
            Outcome::Vibes {
                since,
                items,
                offers: Some(offers),
                ..
            } if since == self.since => match offers.check() {
                Ok(()) => Ok((items, offers)),
                Err(error) => Err(self
                    .session
                    .fail(true, |_| format!("token-max there {error}"))),
            },
            _ => Err(self.session.wrong_result(None)),
        }
    }

    /// End the audit after its writes, and check that the destination ended it cleanly: its
    /// reports of what it wrote stand either way.
    pub fn end(mut self) -> Result<(), ScanError> {
        let sent = self
            .session
            .stdin
            .as_mut()
            .map(|stdin| wire::write(&mut BufWriter::new(stdin), &Answer::Done));
        let sent = matches!(sent, Some(Ok(())));
        if !sent || self.stream.end().is_err() {
            // Ctrl-C stopped the client, which its report of the write came before.
            if cancelled() {
                self.session.stop(true);
                return Ok(());
            }
            return Err(self.session.fail(true, |_| {
                if sent {
                    "token-max sent more than its result after writing".into()
                } else {
                    "the connection closed after writing, before the audit could be ended".into()
                }
            }));
        }
        match self.session.stop(false).and_then(|s| s.code()) {
            Some(0) => Ok(()),
            // Ctrl-C stopped the client after its report and clean end, which already
            // confirm the write; the signal cut nothing short.
            None if cancelled() => Ok(()),
            status => Err(ScanError::new(format!(
                "{}: token-max failed after writing ({})",
                self.session.destination,
                exit(status)
            ))),
        }
    }
}

/// What a broken stream cut short once a destination was asked to write.
const WRITING: &str = "while it was writing, so it may have changed its settings files; check them and their .token-max.bak backups";

/// A destination's stream that is not what this build writes, and the step it cut short.
fn invalid_stream(error: &wire::Error, status: Option<i32>, doing: Option<&str>) -> String {
    let after = doing.map_or(String::new(), |doing| format!(" {doing}"));
    match error {
        wire::Error::Exceeded(limit) => format!(
            "token-max sent more than {limit}, the most this host reads ({}){after}",
            exit(status)
        ),
        wire::Error::Json(error) => format!(
            "invalid SSH audit stream at line {}, column {} ({}){after}",
            error.line(),
            error.column(),
            exit(status)
        ),
    }
}

fn exit(status: Option<i32>) -> String {
    match status {
        Some(code) => format!("exit {code}"),
        None => "terminated".into(),
    }
}

/// What reaches a destination on stdin.
enum Incoming {
    /// How the profiles a report listed pay, which comes first.
    Paid(Paid),
    Request(Request),
    Answer(Answer),
}

/// A destination's side of a walk: its files as it read them, and how to print.
struct Walked {
    owner: Owner,
    style: Style,
    /// What `vibes` has here, from the same scan.
    vibes: Vec<Item>,
    home: Option<String>,
    /// This host's spend every 30 days.
    monthly: crate::totals::Rate,
    since: Option<Millis>,
    /// The report lines whose changes the walk wrote here, which can move what `vibes` advises.
    written: Vec<crate::report::Origin>,
}

impl Walked {
    /// `vibes`' advice as it reads after whatever the walk wrote here, and the changes it
    /// offers, checked against the files as they are now, which the walk goes on with.
    fn advise(&mut self) -> Outcome {
        self.vibes = crate::vibes::settled(std::mem::take(&mut self.vibes), &self.written);
        self.owner = crate::vibes::owner(&self.vibes, self.home.clone(), self.monthly);
        self.advice()
    }

    /// `vibes`' advice and the changes this walk offers for it.
    fn advice(&self) -> Outcome {
        Outcome::Vibes {
            since: self.since,
            items: self.vibes.clone(),
            home: self.home.clone(),
            offers: Some(Box::new(self.owner.offers().clone())),
        }
    }
}

/// Writes the coordinator asked for that are not finished, which a closed stdin must not cut
/// short.
static WRITES: AtomicUsize = AtomicUsize::new(0);

/// Unlink only the executable the cache script launched, in its private cache directory.
fn release_pin() -> io::Result<()> {
    if std::env::var_os("TOKEN_MAX_SSH_PIN").as_deref() != Some("1".as_ref()) {
        return Ok(());
    }
    let exe = std::env::current_exe()?.canonicalize()?;
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|path| Path::new(path).is_absolute())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let mut home = std::env::var_os("HOME").unwrap_or_default();
            home.push("/.cache");
            PathBuf::from(home)
        });
    let dir = exe.parent().unwrap_or(Path::new(""));
    let valid_name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".run."))
        .is_some_and(|suffix| {
            suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    let cache = base.join("token-max/ssh").canonicalize()?;
    if !valid_name || dir.parent() != Some(cache.as_path()) || !exe.ends_with("token-max") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected executable path",
        ));
    }
    std::fs::remove_file(&exe)?;
    std::fs::remove_dir(dir)
}

/// Run as an SSH audit destination: scan this host, stream what the coordinator's job asks for
/// to stdout and return the exit code. For a walk, then answer the coordinator's reviews,
/// write the changes it confirms, and go on to `vibes`' walk when it asks, until it is done.
///
/// Diagnostics travel in the stream, since the coordinator discards this host's stderr. A
/// report first lists the Claude profiles whose billing picks their main TTL's default and
/// scans once the coordinator says how they pay. The coordinator's request arrives on stdin
/// while this host scans, and the audit stops when stdin closes, which happens when the
/// coordinator or its connection ends, unless it already asked this host to write.
pub fn serve(since: Option<Millis>, scope: Scope) -> u8 {
    let pin = release_pin();
    let (sender, incoming) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = BufReader::new(io::stdin());
        let mut stream = Stream::new(&mut stdin, Limit::NONE);
        if matches!(scope, Scope::Report { .. }) {
            let Ok(paid) = stream.value::<Paid>(Limit::NONE) else {
                std::process::exit(2);
            };
            let _ = sender.send(Incoming::Paid(paid));
        }
        let Ok(request) = stream.value::<Request>(Limit::NONE) else {
            // Not this build's coordinator, or it is gone.
            std::process::exit(2);
        };
        let walk = matches!(request.job, Job::Report { walk: true, .. });
        let _ = sender.send(Incoming::Request(request));
        if walk {
            // Ends when the coordinator is done, or exits once stdin closes.
            loop {
                let Ok(answer) = stream.value::<Answer>(Limit::NONE) else {
                    // Once asked to write, the write finishes even if the coordinator goes:
                    // the walk then finds this channel closed.
                    if WRITES.load(Ordering::SeqCst) > 0 {
                        return;
                    }
                    std::process::exit(2);
                };
                if matches!(answer, Answer::Write) {
                    WRITES.fetch_add(1, Ordering::SeqCst);
                }
                let done = matches!(answer, Answer::Done);
                let _ = sender.send(Incoming::Answer(answer));
                if done {
                    return;
                }
            }
        }
        drop(stream);
        let _ = io::copy(&mut stdin, &mut io::sink());
        std::process::exit(2);
    });
    let mut stdout = BufWriter::with_capacity(1 << 16, io::stdout().lock());
    let header = Header {
        token_max_scan: wire::IDENTITY.to_owned(),
    };
    if wire::write(&mut stdout, &header).is_err() {
        return 2;
    }
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        pin.map_err(|_| ssh_error(FailureKind::CacheLink))?;
        let mut discovery =
            DiscoveryOptions::host().map_err(|error| error.with_kind(FailureKind::Discovery))?;
        if matches!(scope, Scope::Report { defaults: true, .. }) {
            discovery.pretend_defaults();
        }
        // The transcript audit reads Claude Code and Codex alone.
        discovery.unreplayed = scope != Scope::Audit;
        // Only a report's card asks whether the token-audit skill is installed.
        discovery.skills = matches!(
            scope,
            Scope::Report {
                defaults: false,
                ..
            }
        );
        let home = std::env::home_dir().map(|dir| dir.to_string_lossy().into_owned());
        if matches!(scope, Scope::Report { .. }) {
            let roots = discover(&discovery)
                .map_err(|error| error.with_kind(FailureKind::Discovery))?
                .billing_roots();
            let profiles = Outcome::Profiles {
                home: home.clone(),
                roots: roots.clone(),
            };
            wire::write(&mut stdout, &profiles)
                .map_err(|_| ScanError::new("the coordinator is gone; no report produced"))?;
            // The stdin thread keeps the sender until it exits this process.
            let Ok(Incoming::Paid(paid)) = incoming.recv() else {
                unreachable!("the answers come first")
            };
            if paid.profiles.keys().any(|root| !roots.contains(root)) {
                return Err(ssh_error(FailureKind::InvalidBilling));
            }
            discovery.billing = paid.profiles;
        }
        let unaudited = match scope {
            Scope::Audit => crate::discovery::unaudited(&discovery),
            _ => vec![],
        };
        let reach = scope.reach();
        let scan = scan(&ScanOptions {
            cache: None,
            discovery,
            since,
            reach,
            reading: None,
        })
        .map_err(|error| error.with_kind(FailureKind::Scan))?;
        // The stdin thread sends the request before anything ends it.
        let Ok(Incoming::Request(request)) = incoming.recv() else {
            unreachable!("the request comes next")
        };
        let asked = match request.job {
            Job::Report { .. } => matches!(scope, Scope::Report { .. }),
            Job::Sessions { .. } => scope == Scope::Sessions,
            Job::Audit { .. } => scope == Scope::Audit,
        };
        if !asked {
            return Err(ssh_error(FailureKind::InvalidJob));
        }
        let (max_cost_per_use_usd, format, walk, advice) = match &request.job {
            Job::Report {
                max_cost_per_use_usd,
                format,
                walk,
                vibes,
            } => (*max_cost_per_use_usd, format, *walk, *vibes),
            Job::Sessions {
                harness,
                limit,
                remotes,
            } => {
                let options = sessions::Options {
                    filter: remotes.as_deref().map_or(Filter::All, Filter::Plain),
                    harness: *harness,
                    limit: *limit,
                };
                let sessions = export(&scan, &request.catalog, &options)
                    .map_err(|error| error.with_kind(FailureKind::Analysis))?;
                return Ok((Outcome::Sessions { since, sessions }, None));
            }
            Job::Audit {
                filter,
                limit,
                since: cutoff,
            } => {
                if since != Some(*cutoff) {
                    return Err(ssh_error(FailureKind::InvalidWindow));
                }
                let options = Options {
                    filter: match filter {
                        AuditFilter::All => Filter::All,
                        AuditFilter::Remotes(keys) => Filter::Plain(keys),
                    },
                    since: *cutoff,
                    limit: *limit,
                };
                let mut audit = Box::new(
                    audit(&scan, &request.catalog, &options)
                        .map_err(|error| error.with_kind(FailureKind::Analysis))?,
                );
                audit.unaudited = crate::audit::skipped(&unaudited, &scan);
                return Ok((Outcome::Audit { since, audit }, None));
            }
        };
        let Rendered {
            printed:
                Printed {
                    listing,
                    change,
                    totals,
                    vibes,
                },
            fixes,
            turned_off,
        } = render(
            scan,
            Render {
                catalog: &request.catalog,
                since,
                now: crate::reader::now(),
                max_cost_per_use_usd,
                format,
                home: home.as_deref(),
                reading: None,
            },
        )
        .map_err(|error| error.with_kind(FailureKind::Analysis))?;
        // A walk of `vibes` alone reads only the files its own changes name.
        let owner = |home: Option<String>| match advice {
            true => crate::vibes::owner(&vibes, home, totals.rate()),
            false => Owner::new(fixes, turned_off, home, totals.rate()),
        };
        let walked = walk.then(|| Walked {
            owner: owner(home.clone()),
            style: format.style(home.clone()),
            vibes: vibes.clone(),
            home: home.clone(),
            monthly: totals.rate(),
            since,
            written: vec![],
        });
        let outcome = match (advice, &walked) {
            (true, Some(walked)) => walked.advice(),
            (true, None) => Outcome::Vibes {
                since,
                items: crate::vibes::resolved(vibes),
                home,
                offers: None,
            },
            (false, walked) => Outcome::Report {
                since,
                listing,
                change,
                totals,
                offers: walked.as_ref().map(|w| Box::new(w.owner.offers().clone())),
                vibes,
            },
        };
        Ok((outcome, walked))
    }))
    .unwrap_or_else(|_| Err(ssh_error(FailureKind::Analysis)));
    let (outcome, walked) = match result {
        Ok((outcome, walked)) => (outcome, walked),
        Err(error) => (Outcome::Error(error.into()), None),
    };
    let failed = matches!(outcome, Outcome::Error(_));
    if wire::write(&mut stdout, &outcome).is_err() || failed {
        return 2;
    }
    match walked {
        Some(walked) => walk_here(walked, &incoming, &mut stdout),
        None => 0,
    }
}

/// Answer the coordinator's reviews of this host's changes and write each one it confirms,
/// `doctor`'s and then `vibes`' when it asks for them, until it is done.
fn walk_here(
    mut walked: Walked,
    incoming: &mpsc::Receiver<Incoming>,
    stdout: &mut impl io::Write,
) -> u8 {
    // The changes last reviewed, which a confirm writes.
    let mut plan: Option<Plan> = None;
    loop {
        // A coordinator that leaves without saying it is done closes stdin, which exits this
        // process unless a write was under way.
        let Ok(Incoming::Answer(answer)) = incoming.recv() else {
            return 2;
        };
        let kind = match answer {
            Answer::Review { .. } | Answer::Diff { .. } | Answer::Done => FailureKind::Review,
            Answer::Write => FailureKind::Write,
            Answer::Vibes => FailureKind::Advice,
        };
        let write = kind == FailureKind::Write;
        let outcome = panic::catch_unwind(AssertUnwindSafe(|| match answer {
            Answer::Done => Ok(None),
            Answer::Review { events } => {
                // Checked against the files as they were read, which the coordinator's report
                // of the answers leaves to this host.
                let reviewed = walked.owner.plan(&events)?;
                let preview = preview(&reviewed, &walked.style);
                let counts = (reviewed.file_count(), reviewed.change_count());
                plan = Some(reviewed);
                Ok(Some(Outcome::Reviewed(Reviewed {
                    preview,
                    files: counts.0,
                    changes: counts.1,
                })))
            }
            Answer::Diff { events } => {
                let planned = walked.owner.plan(&events)?;
                Ok(Some(Outcome::Reviewed(Reviewed {
                    preview: diffs(&planned, &walked.style),
                    files: planned.file_count(),
                    changes: planned.change_count(),
                })))
            }
            Answer::Write => match plan.take() {
                Some(plan) => write_plan(&plan).map(|written| {
                    walked.written.extend(plan.accepted());
                    Some(Outcome::Wrote { written })
                }),
                None => Err(ScanError::new(
                    "the walk confirmed changes it had not reviewed; no settings were changed",
                )
                .into()),
            },
            Answer::Vibes => {
                plan = None;
                Ok(Some(walked.advise()))
            }
        }))
        .unwrap_or_else(|_| {
            // A write that panicked may have written any of its files.
            Err(if write {
                Failed::unknown(ssh_error(kind))
            } else {
                ssh_error(kind).into()
            })
        });
        let outcome = match outcome {
            Ok(None) => return 0,
            Ok(Some(outcome)) => outcome,
            Err(mut error) => {
                if error.error.kind == FailureKind::Unknown {
                    error.error.kind = kind;
                }
                Outcome::Error(error.into())
            }
        };
        let failed = matches!(outcome, Outcome::Error(_));
        let sent = wire::write(stdout, &outcome);
        if write {
            WRITES.fetch_sub(1, Ordering::SeqCst);
        }
        if sent.is_err() || failed {
            return 2;
        }
    }
}

/// A server-side failure whose details are already represented by its category.
fn ssh_error(kind: FailureKind) -> ScanError {
    ScanError::new(kind.description().unwrap_or("remote command failed")).with_kind(kind)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use sha2::{Digest, Sha256};

    use super::{COPY, CRABX, PLATFORM, RUN, SUM, copy_command, remote};
    use crate::test_support::Workspace;

    fn script(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The build every stand-in reports unless a test says another.
    const BUILD: &str = "0123456789ab";

    /// A stand-in release binary of `version` and `build`.
    fn release(path: &Path, version: &str, build: &str) {
        script(
            path,
            &format!(
                r#"case "$1" in --version) echo {version} ;; --ssh-build) echo {build} ;; *) echo "ran $*" ;; esac"#
            ),
        );
    }

    /// A `crabx` that fetches a `token-max` of `build`, which `npx -y @kixel/crabx` runs the
    /// same way, and prints what it was run with.
    fn crabx(path: &Path, build: &str) {
        script(
            path,
            &format!(
                r#"[ "$1" = -y ] && shift; [ "$1" = @kixel/crabx ] && shift; [ "$1" = --require-attestation ] && shift; case "$2" in --ssh-build) echo {build} ;; *) echo "{name} $*" ;; esac"#,
                name = path.file_name().unwrap().to_str().unwrap()
            ),
        );
    }

    /// A binary from before `--ssh-build`, which rejects it.
    fn before(path: &Path, version: &str) {
        script(
            path,
            &format!(
                r#"[ "$1" = --version ] && echo {version} && exit; echo "unknown option" >&2; exit 2"#
            ),
        );
    }

    /// A `PATH` holding only the commands the scripts run, linked from this one wherever they
    /// are, such as NixOS's store, so an installed `token-max` can't stand in for a test's. Its
    /// leading empty entry and its relative `bin` are the current directory's.
    fn tools(home: &Path) -> String {
        let tools = home.join("tools");
        if !tools.exists() {
            std::fs::create_dir(&tools).unwrap();
            let path = std::env::var_os("PATH").unwrap();
            // Linux ships sha256sum and macOS shasum; either checks a binary.
            let sums = ["sha256sum", "shasum"];
            let required = [
                "sh", "uname", "cat", "mkdir", "mktemp", "chmod", "mv", "rm", "find", "touch",
                "ln", "rmdir",
            ];
            for tool in required.into_iter().chain(["getconf"]).chain(sums) {
                let Some(found) = std::env::split_paths(&path)
                    .map(|dir| dir.join(tool))
                    .find(|file| file.is_file())
                else {
                    assert!(
                        sums.contains(&tool) || tool == "getconf",
                        "{tool} is not on PATH"
                    );
                    continue;
                };
                let found = std::env::current_dir().unwrap().join(found);
                std::os::unix::fs::symlink(found, tools.join(tool)).unwrap();
            }
        }
        format!(":bin:{}", tools.display())
    }

    /// `script` as a destination's `sh` runs it, with `home` and only [`tools`].
    fn command(home: &Path, script: &str, args: &[&str]) -> Command {
        login(home, &remote(script, args))
    }

    fn login(home: &Path, command_line: &str) -> Command {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(command_line)
            .env_clear()
            .env("HOME", home)
            .env("PATH", tools(home))
            .current_dir(home);
        command
    }

    /// Run `script` as a destination's `sh` does, returning its status and stdout.
    fn sh(home: &Path, script: &str, args: &[&str]) -> (Option<i32>, String) {
        let output = command(home, script, args).output().unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
        )
    }

    fn cache(home: &Path) -> PathBuf {
        home.join(".cache/token-max/ssh")
    }

    /// A `getconf` on `home`'s `PATH` that reports glibc `version`, as Linux does.
    fn glibc(home: &Path, version: &str) {
        tools(home);
        let path = home.join("tools/getconf");
        let _ = std::fs::remove_file(&path);
        script(&path, &format!("echo glibc {version}"));
    }

    fn cached(home: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(cache(home))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn scripts_survive_single_quoting() {
        for script in [PLATFORM, RUN, SUM, COPY, CRABX] {
            assert!(!script.contains(['\'', '\\']), "{script}");
            let command = remote(script, &[]);
            assert!(!command.contains('\n'), "{command}");
            assert!(!command.replace("'\\!'", "").contains('!'), "{command}");
        }
    }

    #[test]
    fn arguments_with_quotes_and_exclamation_marks_arrive_whole() {
        let workspace = Workspace::new();
        let args = ["it's", "a!b", "'; touch pwned; '", "x y"];
        let (status, stdout) = sh(&workspace.home, r#"printf "%s|" "$@""#, &args);
        assert_eq!(status, Some(0));
        assert_eq!(stdout, "it's|a!b|'; touch pwned; '|x y|");
        assert!(!workspace.home.join("pwned").exists());
    }

    #[test]
    fn a_relative_cache_directory_is_ignored() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let args = [os, arch, "token-max-copy", "0.0.1", BUILD, "doctor"];
        release(
            &home.join("relative/token-max/ssh/token-max-copy"),
            "0.0.1",
            BUILD,
        );
        let output = command(home, RUN, &args)
            .env("XDG_CACHE_HOME", "relative")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "copy\n");
        let absolute = home.join("elsewhere");
        let copy = absolute.join("token-max/ssh/token-max-copy");
        release(&copy, "0.0.1", BUILD);
        let output = command(home, RUN, &args)
            .env("XDG_CACHE_HOME", &absolute)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("run {}\nran doctor\n", copy.display())
        );
    }

    #[test]
    fn the_run_script_picks_this_build_or_says_how_to_get_it() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let run = |os: &str, version: &str, build: &str| {
            sh(
                home,
                RUN,
                &[os, arch, "token-max-copy", version, build, "doctor"],
            )
        };
        // The run line names what it runs.
        let ran = |path: &Path| (Some(0), format!("run {}\nran doctor\n", path.display()));
        let skipped = |build: &str, path: &Path| format!("skipped {build} {}\n", path.display());
        // Nothing there yet, and nothing to fetch it with.
        assert_eq!(run(os, "0.0.1", BUILD), (Some(0), "copy\n".into()));
        assert_eq!(run("plan9", "0.0.1", BUILD), (Some(0), "nocrabx\n".into()));
        // Only on another platform does an installed binary stand in for this build: the first
        // whose build is this one, whatever its version, past any that is another.
        let cargo = home.join(".cargo/bin/token-max");
        let local = home.join(".local/bin/token-max");
        release(&cargo, "0.0.1", "aaaaaaaaaaaa");
        release(&local, "0.0.1", "bbbbbbbbbbbb");
        assert_eq!(run(os, "0.0.1", "aaaaaaaaaaaa"), (Some(0), "copy\n".into()));
        assert_eq!(run("plan9", "0.0.1", "bbbbbbbbbbbb"), ran(&local));
        let (status, stdout) = run("plan9", "0.0.1", "aaaaaaaaaaaa");
        assert_eq!(status, Some(0));
        assert_eq!(
            stdout,
            format!(
                "{}run {}\nran doctor\n",
                skipped("bbbbbbbbbbbb", &local),
                cargo.display()
            )
        );
        // None is this build: each says what it is, and with nothing to fetch it, so does that.
        assert_eq!(
            run("plan9", "0.0.1", BUILD),
            (
                Some(0),
                format!(
                    "{}{}nocrabx\n",
                    skipped("bbbbbbbbbbbb", &local),
                    skipped("aaaaaaaaaaaa", &cargo)
                )
            )
        );
        // One that cannot report a build, such as a release from before `--ssh-build`, is
        // skipped like one of another, though it reports this version.
        before(&local, "0.0.1");
        assert_eq!(
            run("plan9", "0.0.1", "aaaaaaaaaaaa"),
            (
                Some(0),
                format!(
                    "{}run {}\nran doctor\n",
                    skipped("?", &local),
                    cargo.display()
                )
            )
        );
        // And so is one whose answer is not a fingerprint.
        script(&local, r#"echo "not a build; rm -rf /""#);
        assert_eq!(
            run("plan9", "0.0.1", "aaaaaaaaaaaa").1,
            format!(
                "{}run {}\nran doctor\n",
                skipped("?", &local),
                cargo.display()
            )
        );
        std::fs::remove_file(&local).unwrap();
        std::fs::remove_file(&cargo).unwrap();
        // Neither the empty entry in this `PATH` nor its relative `bin` is a directory to
        // trust: both are the current directory, the home here.
        release(&home.join("token-max"), "0.0.1", BUILD);
        release(&home.join("bin/token-max"), "0.0.1", BUILD);
        crabx(&home.join("crabx"), BUILD);
        crabx(&home.join("bin/crabx"), BUILD);
        assert_eq!(run("plan9", "0.0.1", BUILD), (Some(0), "nocrabx\n".into()));
        std::fs::remove_file(home.join("token-max")).unwrap();
        std::fs::remove_file(home.join("bin/token-max")).unwrap();
        std::fs::remove_file(home.join("crabx")).unwrap();
        std::fs::remove_file(home.join("bin/crabx")).unwrap();
        // The copy on this platform runs from its cache.
        script(&cache(home).join("token-max-copy"), r#"echo "copy $*""#);
        let copy = cache(home).join("token-max-copy");
        assert_eq!(
            run(os, "0.0.1", BUILD),
            (Some(0), format!("run {}\ncopy doctor\n", copy.display()))
        );
    }

    #[test]
    fn crabx_then_npx_fetch_a_build_where_no_installed_one_is_this_one() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let run = |os: &str, build: &str| {
            sh(
                home,
                RUN,
                &[os, arch, "token-max-copy", "0.0.1", build, "doctor"],
            )
        };
        // Sending the copy is the answer until one is cached, and one that does not run is
        // passed over, on every platform, to what installed builds and crabx can do.
        assert_eq!(run(os, BUILD), (Some(0), "copy\n".into()));
        script(&cache(home).join("token-max-copy"), "exit 127");
        glibc(home, "2.35");
        assert_eq!(run(os, BUILD), (Some(0), "rejected\nnocrabx\n".into()));
        // crabx in an install directory a login shell's `PATH` lacks, pinned to this version.
        let crab = home.join(".local/bin/crabx");
        crabx(&crab, BUILD);
        assert_eq!(
            run(os, BUILD),
            (
                Some(0),
                format!(
                    "rejected\nrun {0} --require-attestation token-max@0.0.1\ncrabx token-max@0.0.1 doctor\n",
                    crab.display()
                )
            )
        );
        // A crabx that fetches another build is skipped, and npx is tried next.
        crabx(&crab, "cccccccccccc");
        let skip = format!(
            "skipped cccccccccccc {} --require-attestation token-max@0.0.1\n",
            crab.display()
        );
        assert_eq!(run("plan9", BUILD), (Some(0), format!("{skip}none\n")));
        let npx = home.join(".cargo/bin/npx");
        crabx(&npx, BUILD);
        assert_eq!(
            run("plan9", BUILD),
            (
                Some(0),
                format!(
                    "{skip}run {0} -y @kixel/crabx --require-attestation token-max@0.0.1\nnpx token-max@0.0.1 doctor\n",
                    npx.display()
                )
            )
        );
        // An installed token-max that is this build comes before either.
        release(&home.join(".local/bin/token-max"), "0.0.1", BUILD);
        assert!(run("plan9", BUILD).1.starts_with(&format!(
            "run {}\n",
            home.join(".local/bin/token-max").display()
        )));
    }

    #[test]
    fn an_install_directory_the_person_set_may_be_relative_but_a_path_entry_may_not() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        crabx(&home.join("mine/crabx"), BUILD);
        crabx(&home.join("bin/crabx"), BUILD);
        let args = [
            "plan9",
            std::env::consts::ARCH,
            "token-max-copy",
            "0.0.1",
            BUILD,
        ];
        let output = command(home, RUN, &args)
            .env("CRABX_INSTALL_DIR", "mine")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "run mine/crabx --require-attestation token-max@0.0.1\ncrabx token-max@0.0.1\n"
        );
        assert_eq!(sh(home, RUN, &args), (Some(0), "nocrabx\n".into()));
    }

    #[test]
    fn a_cached_copy_that_cannot_be_executed_is_passed_over_not_asked_for_again() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let args = [os, arch, "token-max-copy", "0.0.1", BUILD, "doctor"];
        glibc(home, "2.35");
        // As on a `noexec` mount, where the shell's own `-x` test already says no.
        let copy = cache(home).join("token-max-copy");
        release(&copy, "0.0.1", BUILD);
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            sh(home, RUN, &args),
            (Some(0), "rejected\nnocrabx\n".into())
        );
    }

    #[test]
    fn a_cached_copy_that_does_not_run_is_judged_by_running_it_each_time() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let args = [os, arch, "token-max-copy", "0.0.1", BUILD, "doctor"];
        glibc(home, "2.35");
        let copy = cache(home).join("token-max-copy");
        // Sent once and cached though it does not run, which is not sent again.
        script(&copy, "exit 127");
        assert_eq!(
            sh(home, RUN, &args),
            (Some(0), "rejected\nnocrabx\n".into())
        );
        // Whatever shares the cache, or an upgrade there, that makes it run is then used.
        script(&copy, r#"echo "copy $*""#);
        assert_eq!(
            sh(home, RUN, &args),
            (Some(0), format!("run {}\ncopy doctor\n", copy.display()))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn crabx_is_not_offered_where_a_rejected_linux_copy_says_it_cannot_run() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let args = [os, arch, "token-max-copy", "0.0.1", BUILD, "doctor"];
        script(&cache(home).join("token-max-copy"), "exit 127");
        let verdict = |home: &Path| sh(home, RUN, &args).1;
        // From crabx's glibc 2.28 on, and only a version `getconf` reports.
        for (version, expected) in [
            ("2.35", "nocrabx"),
            ("2.28", "nocrabx"),
            ("3.0", "nocrabx"),
            ("2.27", "oldlibc"),
            ("2.17", "oldlibc"),
            ("1.9", "oldlibc"),
            ("x.y", "oldlibc"),
        ] {
            glibc(home, version);
            assert_eq!(
                verdict(home),
                format!("rejected\n{expected}\n"),
                "{version}"
            );
        }
        // A system with no `getconf` on an absolute `PATH` entry, such as musl, reports none. One
        // in a relative entry, or the empty one, is the directory the shell started in, and is
        // never run.
        let _ = std::fs::remove_file(home.join("tools/getconf"));
        let planted = "echo planted >\"$HOME/getconf.ran\"; echo glibc 2.35";
        script(&home.join("getconf"), planted);
        script(&home.join("bin/getconf"), planted);
        assert_eq!(verdict(home), "rejected\noldlibc\n");
        assert!(!home.join("getconf.ran").exists());
        // A crabx that is there is tried whatever the glibc, and a copy that runs needs none.
        crabx(&home.join(".local/bin/crabx"), BUILD);
        assert!(verdict(home).contains("run "), "{}", verdict(home));
    }

    #[test]
    fn crabxs_launchers_are_not_probed_wherever_their_crabx_is() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let args = [
            "plan9",
            std::env::consts::ARCH,
            "token-max-copy",
            "0.0.1",
            BUILD,
            "doctor",
        ];
        // Found on the `PATH` before the install directory holding crabx, so only a search
        // that finds crabx first can tell it.
        crabx(&home.join(".local/bin/crabx"), BUILD);
        let elsewhere = home.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(home.join(".local/bin/crabx"), elsewhere.join("token-max"))
            .unwrap();
        let output = command(home, RUN, &args)
            .env("PATH", format!("{}{}", elsewhere.display(), tools(home)))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!(
                "run {} --require-attestation token-max@0.0.1\ncrabx token-max@0.0.1 doctor\n",
                home.join(".local/bin/crabx").display()
            )
        );
    }

    #[test]
    fn crabxs_own_launcher_is_not_probed_but_left_to_the_pinned_run() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let bin = home.join(".local/bin");
        crabx(&bin.join("crabx"), BUILD);
        // `crabx install token-max` links the launcher to crabx, which would run what it
        // saved, whether or not that release has a verified attestation.
        std::os::unix::fs::symlink(bin.join("crabx"), bin.join("token-max")).unwrap();
        let args = [
            "plan9",
            std::env::consts::ARCH,
            "token-max-copy",
            "0.0.1",
            BUILD,
            "doctor",
        ];
        assert_eq!(
            sh(home, RUN, &args),
            (
                Some(0),
                format!(
                    "run {} --require-attestation token-max@0.0.1\ncrabx token-max@0.0.1 doctor\n",
                    bin.join("crabx").display()
                )
            )
        );
        // A `token-max` that is only beside it is another file, and is probed as before.
        std::fs::remove_file(bin.join("token-max")).unwrap();
        release(&bin.join("token-max"), "0.0.1", BUILD);
        assert_eq!(
            sh(home, RUN, &args),
            (
                Some(0),
                format!("run {}\nran doctor\n", bin.join("token-max").display())
            )
        );
    }

    #[test]
    fn a_candidate_reads_no_stdin_but_the_one_that_runs_does() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let installed = home.join(".local/bin/token-max");
        script(
            &installed,
            r#"case "$1" in --ssh-build) cat >/dev/null; echo aaaaaaaaaaaa ;; *) cat ;; esac"#,
        );
        let crab = home.join(".local/bin/crabx");
        script(&crab, r#"cat >/dev/null; echo bbbbbbbbbbbb"#);
        let input = home.join("input");
        std::fs::write(&input, "kept\n").unwrap();
        let output = command(
            home,
            RUN,
            &[
                "plan9",
                std::env::consts::ARCH,
                "token-max-copy",
                "0.0.1",
                "aaaaaaaaaaaa",
            ],
        )
        .stdin(std::fs::File::open(&input).unwrap())
        .output()
        .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("run {}\nkept\n", installed.display())
        );
    }

    #[test]
    fn the_run_line_keeps_a_path_that_echo_would_cut() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        // dash's `echo`, the `sh` of Debian and Ubuntu, stops output at a `\c`.
        let cache = home.join("x\\cy");
        let copy = cache.join("token-max/ssh/token-max-copy");
        script(&copy, r#"echo "copy $*""#);
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let output = command(
            home,
            RUN,
            &[os, arch, "token-max-copy", "0.0.1", BUILD, "doctor"],
        )
        .env("XDG_CACHE_HOME", &cache)
        .output()
        .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("run {}\ncopy doctor\n", copy.display())
        );
    }

    #[test]
    fn the_copy_script_caches_only_an_intact_binary_and_says_whether_it_runs() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let binary = home.join("binary");
        script(
            &binary,
            r#"[ "$1" = --version ] && [ ! -e "$HOME/.cache/token-max/ssh/token-max-copy" ]"#,
        );
        let bytes = std::fs::read(&binary).unwrap();
        let hash = crate::safe::hex(&Sha256::digest(&bytes));
        let copy = |name: &str, sha256: &str, binary: &Path| {
            let output = login(home, &copy_command(name, sha256))
                .stdin(std::fs::File::open(binary).unwrap())
                .output()
                .unwrap();
            output.status.code()
        };
        // Another build's copy, which an audit may be running, is left alone.
        let other = cache(home).join("token-max-0000000000000000");
        script(&other, "exit 2");
        assert_eq!(copy("token-max-copy", &"0".repeat(64), &binary), Some(6));
        assert_eq!(cached(home), ["token-max-0000000000000000"]);
        assert_eq!(copy("token-max-copy", &hash, &binary), Some(0));
        assert_eq!(
            cached(home),
            ["token-max-0000000000000000", "token-max-copy"]
        );
        let path = cache(home).join("token-max-copy");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // Only its user may use it.
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // Replacing a published name must leave any launch pin to the old inode intact.
        let pin = home.join("pin");
        std::fs::hard_link(&path, &pin).unwrap();
        let replacement = home.join("replacement");
        script(&replacement, "exit 0");
        let new_bytes = std::fs::read(&replacement).unwrap();
        let hash = crate::safe::hex(&Sha256::digest(&new_bytes));
        assert_eq!(copy("token-max-copy", &hash, &replacement), Some(0));
        assert_eq!(std::fs::read(&path).unwrap(), new_bytes);
        assert_eq!(std::fs::read(&pin).unwrap(), bytes);
        // An intact binary that does not run is cached all the same and reported, so the run
        // script finds it there and never needs it sent again.
        let broken = home.join("broken");
        script(&broken, "exit 127");
        let hash = crate::safe::hex(&Sha256::digest(std::fs::read(&broken).unwrap()));
        assert_eq!(copy("token-max-broken", &hash, &broken), Some(4));
        assert_eq!(
            cached(home),
            [
                "token-max-0000000000000000",
                "token-max-broken",
                "token-max-copy"
            ]
        );
    }

    #[test]
    fn pruning_keeps_recent_copies_and_does_not_interrupt_launch() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let recent = "token-max-0000000000000000";
        let active = "token-max-1111111111111111";
        let expired = "token-max-2222222222222222";
        let installed = "token-max-3333333333333333";
        let age = |name: &str| {
            std::fs::File::open(cache(home).join(name))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH)
                .unwrap();
        };
        let retire =
            r#"if [ "$TOKEN_MAX_SSH_PIN" = 1 ]; then rm -f "$0" && rmdir "${0%/*}" || exit 1; fi"#;
        script(
            &cache(home).join(recent),
            &format!(r#"[ "$1" = --version ] && exit 0; {retire}"#),
        );
        age(recent);
        let run = |name| command(home, RUN, &[os, arch, name, "0.0.1", BUILD, "doctor"]);
        assert!(run(recent).output().unwrap().status.success());

        script(&cache(home).join(expired), "exit 2");
        age(expired);
        let abandoned = ".run.000000";
        script(&cache(home).join(abandoned).join("token-max"), "exit 2");
        age(abandoned);
        let partial = ".copy.000000";
        std::fs::write(cache(home).join(partial), b"partial upload").unwrap();
        age(partial);
        let uploading = ".copy.111111";
        std::fs::write(cache(home).join(uploading), b"current upload").unwrap();

        let binary = home.join("binary");
        release(&binary, "0.0.1", BUILD);
        let hash = crate::safe::hex(&Sha256::digest(std::fs::read(&binary).unwrap()));
        // Finish the deletion selected below while RUN is probing, after it refreshed the mtime.
        script(
            &home.join("prune"),
            &format!(
                r#"rm -f "$HOME/.cache/token-max/ssh/{active}" || exit 1; {} <"$HOME/binary""#,
                copy_command(installed, &hash)
            ),
        );
        let active = cache(home).join(active);
        script(
            &active,
            &format!(
                r#"if [ "$1" = --version ]; then exec "$HOME/prune"; fi; {retire}; echo audited"#
            ),
        );
        age(active.file_name().unwrap().to_str().unwrap());
        let selected = sh(
            home,
            r#"find "$1" -maxdepth 0 -type f -mtime +30 -print"#,
            &[active.to_str().unwrap()],
        );
        assert_eq!(selected, (Some(0), format!("{}\n", active.display())));
        let output = run(active.file_name().unwrap().to_str().unwrap())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("run {}\naudited\n", active.display())
        );
        assert_eq!(cached(home), [uploading, recent, installed]);
    }

    #[test]
    fn the_crabx_script_installs_nothing_it_failed_to_download() {
        let workspace = Workspace::new();
        let home = &workspace.home;
        // Without curl there is nothing to run.
        assert_eq!(sh(home, CRABX, &[]), (Some(7), String::new()));
        // A download that fails runs nothing, though the installer is piped to `sh`.
        let tools = home.join("tools");
        script(
            &tools.join("curl"),
            r#"echo "$*" >"$HOME/curl.args"; exit 22"#,
        );
        assert_eq!(sh(home, CRABX, &[]).0, Some(8));
        assert_eq!(
            std::fs::read_to_string(home.join("curl.args")).unwrap(),
            "--proto =https --tlsv1.2 -fsSL https://crabx.kixel.me/install.sh\n"
        );
        script(
            &tools.join("curl"),
            r#"echo 'echo installed >"$HOME/installed"'"#,
        );
        assert_eq!(sh(home, CRABX, &[]).0, Some(0));
        assert_eq!(
            std::fs::read_to_string(home.join("installed")).unwrap(),
            "installed\n"
        );
        script(&tools.join("curl"), "echo 'exit 3'");
        assert_eq!(sh(home, CRABX, &[]).0, Some(9));
        // It installs only crabx, whatever crates the shell there asks its installer to add.
        script(
            &tools.join("curl"),
            r#"echo 'echo "[$CRABX_INSTALL]" >"$HOME/seen"'"#,
        );
        let status = command(home, CRABX, &[])
            .env("CRABX_INSTALL", "other-crate")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(0));
        assert_eq!(std::fs::read_to_string(home.join("seen")).unwrap(), "[]\n");
    }
}
