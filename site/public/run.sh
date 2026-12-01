#!/bin/sh
# Retired: this was 0.1.0's way to run token-max without installing it, and stays only so
# links to it explain where to go instead of failing with a 404.

# Everything is in a function, so a truncated download runs nothing.
main() {
	cat >&2 <<'MSG'
token-max: run.sh is retired. Run token-max through crabx, which checks the release's attestation,
from your home directory, since npx in a checkout can run that checkout's own packages:

  cd ~ && npx @kixel/crabx token-max doctor

Or install it:

  curl -LsSf https://max.kixel.me/install.sh | sh

https://max.kixel.me and https://github.com/kixel-ai/token-max#install list every way.
MSG
	exit 1
}

main
