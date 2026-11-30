# Installs token-max through crabx's installer, which installs crabx and then runs
# `crabx install token-max`, checking the release's attestation:
#
#   irm https://max.kixel.me/install.ps1 | iex
#
# CRABX_INSTALL_DIR picks the directory instead of ~\.local\bin, as
# https://crabx.kixel.me/install.ps1 documents.
#
# Run through iex, `exit` would close the user's window, so errors throw instead.

& {
	$ErrorActionPreference = 'Stop'
	$installer = 'https://crabx.kixel.me/install.ps1'
	# curl.exe, from Windows 10 1803, as crabx's own instructions use: its site serves the script
	# as a download, which irm would not hand back as text.
	$script = curl.exe --proto '=https' --tlsv1.2 -fsSL $installer | Out-String
	if ($LASTEXITCODE) { throw "token-max: could not download $installer" }
	& ([scriptblock]::Create($script)) token-max
}
