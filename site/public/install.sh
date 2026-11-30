#!/bin/sh
# Installs token-max through crabx's installer, which installs crabx and then runs
# `crabx install token-max`, checking the release's attestation:
#
#   curl -LsSf https://max.kixel.me/install.sh | sh
#
# CRABX_INSTALL_DIR picks the directory instead of ~/.local/bin, as
# https://crabx.kixel.me/install.sh documents.

# Everything is in a function, so a truncated download runs nothing.
main() {
	set -eu
	installer=https://crabx.kixel.me/install.sh
	# Read whole first, so a failed download runs nothing.
	script=$(curl --proto '=https' --tlsv1.2 -fsSL "$installer") || {
		echo "token-max: could not download $installer" >&2
		exit 1
	}
	printf '%s\n' "$script" | sh -s -- token-max
}

main
