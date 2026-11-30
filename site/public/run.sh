#!/bin/sh
# Runs `token-max doctor` from the latest release without installing it:
#
#   curl -LsSf https://max.kixel.me/run.sh | sh
#   curl -LsSf https://max.kixel.me/run.sh | sh -s -- --since 2026-11-01
#
# The binary is cached under ${XDG_CACHE_HOME:-~/.cache}/token-max/run and reused while it
# is the latest. Each release's binary stays there until deleted, so no run removes one
# another is about to start. crabx (https://crabx.kixel.me) checks a release's attestation
# instead; this script trusts GitHub's HTTPS, as a curl-to-sh install does.
# TOKEN_MAX_RELEASES points at another copy of the releases, for tests.

# Everything is in a function, so a truncated download runs nothing.
main() {
	set -eu
	releases=${TOKEN_MAX_RELEASES:-https://github.com/kixel-ai/token-max/releases}

	for tool in curl tar uname mktemp; do
		command -v "$tool" >/dev/null || fail "$tool is required"
	done
	case "$(uname -s)" in
	Linux) os=unknown-linux-musl ;;
	Darwin) os=apple-darwin ;;
	*) fail "there is no prebuilt token-max for $(uname -s); see https://github.com/kixel-ai/token-max#install" ;;
	esac
	case "$(uname -m)" in
	x86_64 | amd64) arch=x86_64 ;;
	aarch64 | arm64) arch=aarch64 ;;
	*) fail "there is no prebuilt token-max for $(uname -m); see https://github.com/kixel-ai/token-max#install" ;;
	esac
	target=$arch-$os

	# GitHub redirects /releases/latest to /releases/tag/<tag>, or to /releases when there is none.
	latest=$(curl -sSf -o /dev/null -w '%{redirect_url}' "$releases/latest") ||
		fail "could not reach $releases"
	tag=${latest##*/}
	case "$tag" in
	v[0-9]*) ;;
	*) fail "$releases has no release yet" ;;
	esac
	case "$tag" in
	*[!0-9A-Za-z.+-]*) fail "unexpected release tag $tag" ;;
	esac

	cache=${XDG_CACHE_HOME:-$HOME/.cache}/token-max/run
	# The target too, since hosts of different platforms can share a home.
	bin=$cache/token-max-$tag-$target
	if [ ! -x "$bin" ]; then
		mkdir -p "$cache"
		# Beside the cache, so the final move is an atomic rename.
		tmp=$(mktemp -d "$cache/.download.XXXXXX")
		trap 'rm -rf "$tmp"' EXIT
		# crabx's pipeline names each archive and the directory in it this way.
		folder=token-max-$target-$tag
		archive=$folder.tgz
		echo "token-max: downloading $tag for $target" >&2
		curl -LsSf -o "$tmp/$archive" "$releases/download/$tag/$archive" ||
			fail "could not download $archive"
		tar -xzf "$tmp/$archive" -C "$tmp" "$folder/token-max" ||
			fail "could not unpack $archive; nothing was run"
		mv -f "$tmp/$folder/token-max" "$bin"
		rm -rf "$tmp"
		trap - EXIT
	fi

	# Piped into sh, stdin is the script, so doctor would see no terminal and never prompt.
	if [ ! -t 0 ] && (exec </dev/tty) 2>/dev/null; then
		exec "$bin" doctor "$@" </dev/tty
	fi
	exec "$bin" doctor "$@"
}

fail() {
	echo "token-max: $1" >&2
	exit 1
}

main "$@"
