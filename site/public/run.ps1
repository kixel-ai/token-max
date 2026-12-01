# Retired: this was 0.1.0's way to run token-max without installing it, and stays only so
# links to it explain where to go instead of failing with a 404.
#
# Run through iex, `exit` would close the user's window, so it throws instead.

throw @'
token-max: run.ps1 is retired. Run token-max through crabx, which checks the release's attestation,
from your home directory, since npx in a checkout can run that checkout's own packages:

  cd ~; npx.cmd @kixel/crabx token-max doctor

Or install it:

  irm https://max.kixel.me/install.ps1 | iex

https://max.kixel.me and https://github.com/kixel-ai/token-max#install list every way.
'@
