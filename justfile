# Local validation; CI runs this plus the tests on Windows, and on macOS after merges that touch the build.
# Cheapest first, so a dangling quest link fails before the build.
check:
    quest check
    just lockfile
    cargo fmt --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo test --locked
    if [ "$(uname)" = Linux ] && sudo -n true 2>/dev/null; then just zero-network; else echo "zero-network: skipped, it needs Linux and passwordless sudo"; fi

run *args:
    cargo run --release --locked -- {{args}}

# Fail if Cargo.lock holds an HTTP or TLS client crate, so the binary has no code to reach a
# network with; `zero-network` checks the same at run time.
lockfile:
    ! grep -E '^name = "(ureq|reqwest|hyper|h2|rustls|native-tls|openssl|curl|isahc|attohttpc|webpki)(-[a-z0-9-]+)?"$' Cargo.lock

# Run doctor, vibes, sessions and audit on a synthetic home in an empty network namespace,
# tracing them and every child process, and fail on any IPv4 or IPv6 socket, even one that
# could not connect. Linux only, with sudo for the namespace; the commands run as this user.
zero-network:
    #!/usr/bin/env bash
    set -euo pipefail
    for tool in unshare setpriv strace python3; do
        command -v "$tool" > /dev/null || { echo "zero-network: needs $tool on Linux, where nix develop adds strace and python3" >&2; exit 1; }
    done
    cargo build --locked
    bin="$PWD/target/debug/token-max"
    dir="$PWD/.tmp/zero-network"
    rm -rf "$dir"
    mkdir -p "$dir"
    python3 assets/demo/home.py "$dir/home"
    # Root makes the namespace, then the command runs as this user, so owner checks on the
    # synthetic home take the path a person's run takes.
    isolated() {
        sudo -E "$(command -v unshare)" -n \
            "$(command -v setpriv)" --reuid="$(id -u)" --regid="$(id -g)" --init-groups \
            env -i HOME="$dir/home" PATH="$PATH" \
            "$(command -v strace)" -f -qq -e trace=%network -o "$dir/$1.trace" "${@:2}"
    }
    # The trace must catch an attempt that fails for want of a network, or it proves nothing.
    if isolated control bash -c 'exec 3<>/dev/tcp/192.0.2.1/9'; then
        echo "zero-network: the control reached a network" >&2
        exit 1
    fi
    grep -q AF_INET "$dir/control.trace"
    for command in doctor vibes sessions "audit --all"; do
        name="${command%% *}"
        # Doctor exits 1 when it recommends a change; 2 is a failure.
        code=0
        isolated "$name" "$bin" $command > "$dir/$name.out" || code=$?
        if [ "$code" -gt 1 ]; then
            echo "zero-network: token-max $command exited $code" >&2
            exit 1
        fi
        if grep AF_INET "$dir/$name.trace"; then
            echo "zero-network: token-max $command opened an IPv4 or IPv6 socket" >&2
            exit 1
        fi
    done
    echo "zero-network: doctor, vibes, sessions and audit opened no IPv4 or IPv6 socket"

# Refresh the bundled public prices from models.dev, keeping the fields pricing reads, one
# model per line so a refresh diffs by model.
prices:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p .tmp
    curl --fail --silent --show-error --proto =https --max-redirs 0 -o .tmp/api.json https://models.dev/api.json
    fetched="$(date -u +%Y-%m-%dT%H:%M:%S.000Z)"
    jq -r '
        def keep: {family, release_date, tool_call, status, modalities: (.modalities | if . == null then null else {output} end), cost}
            | with_entries(select(.value != null));
        to_entries | sort_by(.key)
        | map("\(.key | tojson): {\"models\": {\n"
            + ((.value.models // {}) | to_entries | sort_by(.key) | map("\(.key | tojson): \(.value | keep | tojson)") | join(",\n"))
            + "\n}}")
        | "{\n" + join(",\n") + "\n}"
    ' .tmp/api.json > .tmp/models.json
    jq -e 'length > 0' .tmp/models.json > /dev/null
    mv .tmp/models.json src/prices/models.json
    echo "$fetched" > src/prices/fetched
