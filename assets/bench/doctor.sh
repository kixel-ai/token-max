#!/usr/bin/env bash
# Time `token-max doctor` on a frozen copy of this host's history: an empty scan cache, an
# unchanged history, and one active transcript grown by a few lines, alternating builds.
#
# Usage, from the repository root on Linux with Nix, perf and xfs or btrfs (for reflinks):
#   assets/bench/doctor.sh freeze DIR [TRANSCRIPT]
#   assets/bench/doctor.sh run DIR BIN [cold|unchanged|append]...
#
# freeze reflinks ~/.claude, ~/.claude.json, ~/.codex (without worktrees or credentials),
# OpenCode's data and, where present, T3's statev2.sqlite into DIR/home, checkpoints the T3
# copy, refuses T3 settings that point a provider outside ~, pins the
# price catalog this checkout bundles, and cuts the last 20 lines off TRANSCRIPT (by default
# the newest Claude transcript over 1 MB) into DIR/tail, so `append` can restore them. It
# refuses a transcript that resolves outside DIR/home, so a symlink can never let it cut a live
# transcript, and creates everything private to the caller, since the copy holds session text.
# Recorded working directories are absolute paths outside DIR, which doctor reads live: leave
# them alone between runs.
#
# run runs BIN through each scenario named, by default all three: cold (an empty cache of its
# own, keyed by BIN's resolved path), unchanged (that cache, warm) and append (the tail restored, then cut again after).
# Alternate builds across calls. A build without the scan cache does the same work in all three,
# so one cold run measures it. Every run is `doctor --plain --no-interactive --details` with the
# clock frozen at the copy's time by libfaketime (NO_FAKE_STAT=1 keeps file times real, or every cache key changes
# and every run is cold), pinned to the P-cores with `taskset -c $CORES` (default 0-7) and
# counted with perf's `$EVENT` (default cpu_core/instructions/u). It prints one tab-separated
# line per run: the build's checkout name, scenario, exit code, elapsed seconds, peak RSS KiB,
# instructions and the report's SHA-256 prefix. Each report stays in DIR/reports, the latest
# per build and scenario, beside the history it reports on.
# Run it through `quest gate`.
set -euo pipefail
umask 077

CORES="${CORES:-0-7}"
EVENT="${EVENT:-cpu_core/instructions/u}"

freeze() {
    local dir transcript="${2:-}"
    dir="$(realpath -m "$1")"
    [ ! -e "$dir" ] || {
        echo "freeze: $dir exists" >&2
        exit 1
    }
    if [ -e ~/.t3/userdata/statev2.sqlite ] && [ -e ~/.t3/userdata/settings.json ]; then
        # T3 settings can point a provider at a history home outside the copy, which doctor
        # would then read live: only an empty or home-relative homePath stays inside it.
        nix shell nixpkgs#jq --command jq -e '[.providerInstances // {} | .[] | objects
            | (.config.homePath? | strings | gsub("^\\s+|\\s+$"; "")
                | select(. != "" and . != "~" and (startswith("~/") | not))),
              (.environment? | arrays | .[] | .name?
                | select(. == "CODEX_HOME" or . == "CLAUDE_CONFIG_DIR"))] == []' \
            ~/.t3/userdata/settings.json >/dev/null || {
            echo "freeze: T3 settings point a provider's history outside ~ (homePath, CODEX_HOME or CLAUDE_CONFIG_DIR)" >&2
            exit 1
        }
    fi
    mkdir -p "$dir/home/.local/share"
    # Copy what a symlinked ~/.claude points at, never the link itself, and leave its login out.
    cp -a --reflink=always "$(realpath -e ~/.claude)" "$dir/home/.claude"
    rm -f "$dir/home/.claude/.credentials.json"
    [ ! -e ~/.claude.json ] || cp -a --reflink=always ~/.claude.json "$dir/home/"
    mkdir "$dir/home/.codex"
    for entry in ~/.codex/* ~/.codex/.[!.]*; do
        case "$(basename "$entry")" in worktrees | auth.json* | auth.lock) continue ;; esac
        [ -e "$entry" ] && cp -a --reflink=always "$entry" "$dir/home/.codex/"
    done
    [ ! -d ~/.local/share/opencode ] || cp -a --reflink=always ~/.local/share/opencode "$dir/home/.local/share/"
    if [ -e ~/.t3/userdata/statev2.sqlite ]; then
        mkdir -p "$dir/home/.t3/userdata"
        [ ! -e ~/.t3/userdata/settings.json ] ||
            cp -a ~/.t3/userdata/settings.json "$dir/home/.t3/userdata/"
        for file in ~/.t3/userdata/statev2.sqlite*; do
            cp -a --reflink=always "$file" "$dir/home/.t3/userdata/"
        done
        nix shell nixpkgs#sqlite --command sqlite3 "$dir/home/.t3/userdata/statev2.sqlite" \
            'PRAGMA wal_checkpoint(TRUNCATE);' >/dev/null
    fi
    # After the copies, so every copied file predates the frozen clock.
    date -u '+%F %T' >"$dir/clock"
    cp src/prices/models.json "$dir/prices.json"
    if [ -z "$transcript" ]; then
        transcript="$(find "$dir/home/.claude/projects" -name '*.jsonl' -size +1M -printf '%T@ %p\n' |
            sort -n | tail -1 | cut -d' ' -f2-)"
    else
        transcript="$dir/home/${transcript#"$HOME"/}"
    fi
    [ -f "$transcript" ] || {
        echo "freeze: no transcript to grow" >&2
        exit 1
    }
    transcript="$(inside "$dir" "$transcript")"
    tail -n 20 "$transcript" >"$dir/tail"
    echo $(($(stat -c %s "$transcript") - $(stat -c %s "$dir/tail"))) >"$dir/length"
    echo "$transcript" >"$dir/transcript"
    touch -r "$transcript" "$dir/mtime"
    trim "$dir" "$transcript"
    du -sh --apparent-size "$dir/home" | cut -f1
}

once() {
    local dir="$1" bin="$2" cache="$3" name="$4" scenario="$5"
    local out="$dir/reports/$name-$scenario" stats
    mkdir -p "$dir/reports"
    stats="$(mktemp "$dir/stats.XXXXXX")"
    local code=0
    taskset -c "$CORES" perf stat -x, -e "$EVENT" -o "$stats.perf" \
        /usr/bin/time -f '%e %M' -o "$stats" \
        env -i HOME="$dir/home" PATH="$PATH" TZ=UTC XDG_CACHE_HOME="$cache" \
        LD_PRELOAD="$FAKETIME_LIB" FAKETIME="$CLOCK" NO_FAKE_STAT=1 DONT_FAKE_MONOTONIC=1 \
        "$bin" doctor --plain --no-interactive --details --prices-file "$dir/prices.json" \
        >"$out" 2>/dev/null || code=$?
    read -r elapsed rss < <(tail -1 "$stats")
    local instructions
    instructions="$(grep -v '^#' "$stats.perf" | grep . | cut -d, -f1)"
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$name" "$scenario" "$code" "$elapsed" "$rss" \
        "$instructions	$(sha256sum <"$out" | cut -c1-16)"
    rm -f "$stats" "$stats.perf"
}

# Print FILE's resolved path, refusing one outside DIR/home: trim must never touch live history.
inside() {
    local home file
    home="$(realpath -e "$1/home")"
    file="$(realpath -e "$2")"
    case "$file" in
        "$home"/*) echo "$file" ;;
        *)
            echo "$2 resolves to $file, outside the frozen copy $home" >&2
            exit 1
            ;;
    esac
}

# Cut the restored tail off the grown transcript again, as it was at freeze.
trim() {
    local file
    file="$(inside "$1" "$2")" || exit 1
    truncate -s "$(cat "$1/length")" "$file"
    # Restore its frozen-time mtime: doctor caches only transcripts settled before its clock.
    touch -m -r "$1/mtime" "$file"
}

run() {
    local dir bin name
    # XDG_CACHE_HOME must be absolute, or token-max ignores it.
    dir="$(realpath -e "$1")"
    # Name each build by its resolved path, so builds from different checkouts never share a
    # cache even when called through the same relative path.
    bin="$(realpath -e "$2")"
    name="$(basename "$(dirname "$(dirname "$(dirname "$bin")")")")-$(printf %s "$bin" | sha256sum | cut -c1-8)"
    shift 2
    [ $# -gt 0 ] || set -- cold unchanged append
    local transcript cache="$dir/cache.$name"
    transcript="$(inside "$dir" "$(cat "$dir/transcript")")"
    CLOCK="$(cat "$dir/clock")"
    FAKETIME_LIB="$(nix build --no-link --print-out-paths nixpkgs#libfaketime.out)/lib/libfaketimeMT.so.1"
    # ld.so only warns about a preload it can't open, and the run's stderr is discarded.
    [ "$(env LD_PRELOAD="$FAKETIME_LIB" FAKETIME="$CLOCK" TZ=UTC date '+%F %T')" = "$CLOCK" ] || {
        echo "run: libfaketime does not freeze the clock" >&2
        exit 1
    }
    for scenario in "$@"; do
        case "$scenario" in
            cold)
                rm -rf "$cache"
                once "$dir" "$bin" "$cache" "$name" cold
                ;;
            unchanged) once "$dir" "$bin" "$cache" "$name" unchanged ;;
            append)
                [ "$(stat -c %s "$transcript")" = "$(cat "$dir/length")" ] || {
                    echo "run: $transcript is not at its trimmed length" >&2
                    exit 1
                }
                cat "$dir/tail" >>"$transcript"
                trap 'trim "$dir" "$transcript"' EXIT
                once "$dir" "$bin" "$cache" "$name" append
                trim "$dir" "$transcript"
                trap - EXIT
                ;;
            *)
                echo "run: unknown scenario $scenario" >&2
                exit 2
                ;;
        esac
    done
}

case "${1:-}" in
    freeze)
        shift
        freeze "$@"
        ;;
    run)
        shift
        run "$@"
        ;;
    *)
        sed -n '2,29p' "$0" >&2
        exit 2
        ;;
esac
