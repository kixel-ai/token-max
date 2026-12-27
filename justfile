# Local validation; CI runs this plus the tests on Windows, and on macOS after merges that touch the build.
# Cheapest first, so a dangling quest link fails before the build.
check:
    quest check
    just lockfile
    cargo fmt --check
    cargo clippy --locked --all-targets -- -D warnings
    just prices-test
    just test
    if [ "$(uname)" = Linux ]; then just zero-network; else echo "zero-network: skipped, it needs Linux"; fi

[positional-arguments]
test *args:
    cargo test --locked "$@"

run *args:
    cargo run --release --locked -- {{args}}

# Build the debug binary and print its path, wherever CARGO_TARGET_DIR puts it.
[private]
bin:
    #!/usr/bin/env bash
    set -euo pipefail
    bin="$(cargo build --locked --message-format=json-render-diagnostics \
        | jq -r 'select(.reason == "compiler-artifact" and .target.name == "token-max" and (.target.kind | index("bin"))) | .executable')"
    [ -x "$bin" ] || { echo "cargo built no token-max binary" >&2; exit 1; }
    echo "$bin"

# Fail if Cargo.lock holds an HTTP or TLS client crate, so the binary has no code to reach a
# network with; `zero-network` checks the same at run time. Only grep's "no match" passes: a
# match or an unreadable lockfile fails.
lockfile:
    grep -E '^name = "(ureq|reqwest|hyper|h2|rustls|native-tls|openssl|curl|isahc|attohttpc|webpki)(-[a-z0-9-]+)?"$' Cargo.lock; [ $? -eq 1 ]

# Run doctor, vibes, sessions and audit on a synthetic home in an empty network namespace,
# tracing them and every child process, and fail on any IPv4 or IPv6 socket, even one that
# could not connect. Linux only, with sudo where the system refuses this user a namespace;
# the commands run as this user either way.
zero-network:
    #!/usr/bin/env bash
    set -euo pipefail
    for tool in unshare setpriv strace python3 jq; do
        command -v "$tool" > /dev/null || { echo "zero-network: needs $tool on Linux, where nix develop adds strace and python3" >&2; exit 1; }
    done
    bin="$(just bin)"
    mkdir -p .tmp
    dir="$(mktemp -d "$PWD/.tmp/zero-network.XXXXXX")"
    trap 'rm -rf "$dir"' EXIT
    python3 assets/demo/home.py "$dir/home"
    # Both ways run the command as this user, so owner checks on the synthetic home take the
    # path a person's run takes. Ubuntu's AppArmor policy refuses the unprivileged one.
    if unshare --user --map-current-user --net true 2> /dev/null; then
        namespace=(unshare --user --map-current-user --net)
    elif sudo true; then
        namespace=(sudo -E "$(command -v unshare)" --net
            "$(command -v setpriv)" --reuid="$(id -u)" --regid="$(id -g)" --init-groups)
    else
        echo "zero-network: needs unprivileged user namespaces or sudo" >&2
        exit 1
    fi
    isolated() {
        "${namespace[@]}" env -i HOME="$dir/home" PATH="$PATH" \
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
        # Only grep's "no match" is clean: a match, or a trace it can't read, fails.
        found=0
        grep AF_INET "$dir/$name.trace" || found=$?
        case "$found" in
            1) ;;
            0) echo "zero-network: token-max $command opened an IPv4 or IPv6 socket" >&2; exit 1 ;;
            *) echo "zero-network: cannot read the trace of token-max $command" >&2; exit 1 ;;
        esac
    done
    echo "zero-network: doctor, vibes, sessions and audit opened no IPv4 or IPv6 socket"

# Refresh the bundled public prices from models.dev, keeping the fields pricing reads, one
# model per line so a refresh diffs by model. Every row the fetch drops stays at its last
# known rates, marked deprecated so no recommendation picks them, and a fetch that drops a
# provider or many rows, or zeroes a rate, fails unless src/prices/accepted.json names the
# change. The new files replace the old only once this build's parser accepts the catalog.
prices:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p .tmp
    stage="$(mktemp -d "$PWD/.tmp/prices.XXXXXX")"
    trap 'rm -rf "$stage"' EXIT
    curl --fail --silent --show-error --proto =https --max-redirs 0 -o "$stage/api.json" https://models.dev/api.json
    date -u +%Y-%m-%dT%H:%M:%S.000Z > "$stage/fetched"
    just prices-merge src/prices "$stage/api.json" "$stage"
    # Build with the caller's HOME, where a rustup toolchain and Cargo's registry cache live;
    # only the run sees the empty one.
    bin="$(just bin)"
    # Pricing an empty profile still loads and validates the whole catalog.
    mkdir "$stage/home"
    HOME="$stage/home" "$bin" sessions --claude-dir "$stage/home" --prices-file "$stage/models.json" > /dev/null
    mv "$stage/models.json" src/prices/models.json
    mv "$stage/retired.json" src/prices/retired.json
    mv "$stage/fetched" src/prices/fetched

# Merge a models.dev fetch into the catalog in dir (models.json, retired.json, accepted.json
# and fetched), writing the new models.json and retired.json to out.
[private]
prices-merge dir api out:
    #!/usr/bin/env bash
    set -euo pipefail
    for file in models retired; do
        jq -n -r --slurpfile api "{{api}}" --slurpfile snapshot "{{dir}}/models.json" \
            --slurpfile retired "{{dir}}/retired.json" --slurpfile accepted "{{dir}}/accepted.json" \
            --rawfile fetched "{{dir}}/fetched" --arg out "$file" -f src/prices/refresh.jq > "{{out}}/$file.json"
    done

# Run the price refresh's merge on each synthetic catalog in tests/prices: a case passes when
# it writes the expected models.json and retired.json, or fails with each line of its error.
prices-test:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p .tmp
    stage="$(mktemp -d "$PWD/.tmp/prices-test.XXXXXX")"
    trap 'rm -rf "$stage"' EXIT
    for case in tests/prices/*/; do
        out="$stage/$(basename "$case")"
        mkdir "$out"
        if [ -f "$case/error" ]; then
            if just prices-merge "$case" "$case/api.json" "$out" 2> "$out/stderr"; then
                echo "prices-test: $case merged, but should fail" >&2
                exit 1
            fi
            while IFS= read -r line; do
                grep -qF -- "$line" "$out/stderr" || { echo "prices-test: $case failed without: $line" >&2; cat "$out/stderr" >&2; exit 1; }
            done < "$case/error"
        else
            just prices-merge "$case" "$case/api.json" "$out"
            diff -u "$case/expect/models.json" "$out/models.json"
            diff -u "$case/expect/retired.json" "$out/retired.json"
        fi
    done
    echo "prices-test: $(ls -d tests/prices/*/ | wc -l | tr -d ' ') cases passed"
