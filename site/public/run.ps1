# Runs `token-max doctor` from the latest release without installing it:
#
#   irm https://max.kixel.me/run.ps1 | iex
#   & ([scriptblock]::Create((irm https://max.kixel.me/run.ps1))) --since 2026-11-01
#
# The binary is cached under $env:XDG_CACHE_HOME or ~\.cache, in token-max\run, and reused
# while it is the latest. Each release's binary stays there until deleted, so no run removes
# one another is about to start. crabx (https://crabx.kixel.me) checks a release's attestation
# instead; this script trusts GitHub's HTTPS, as an irm-to-iex install does.
# TOKEN_MAX_RELEASES points at another copy of the releases, for tests.
#
# Run through iex, `exit` would close the user's window: errors throw, and doctor's exit code
# is left in $LASTEXITCODE.

& {
	$ErrorActionPreference = 'Stop'
	# Windows PowerShell's progress bar slows downloads many times over.
	$ProgressPreference = 'SilentlyContinue'
	$releases = if ($env:TOKEN_MAX_RELEASES) { $env:TOKEN_MAX_RELEASES } else { 'https://github.com/kixel-ai/token-max/releases' }

	if (-not [Environment]::Is64BitOperatingSystem) {
		throw 'token-max: there is no prebuilt token-max for 32-bit Windows; see https://github.com/kixel-ai/token-max#install'
	}
	# Windows on Arm runs the x86_64 build under emulation.
	$target = 'x86_64-pc-windows-msvc'

	# GitHub redirects /releases/latest to /releases/tag/<tag>, or to /releases when there is none.
	$request = [Net.WebRequest]::Create("$releases/latest")
	$request.Method = 'HEAD'
	$request.AllowAutoRedirect = $false
	$response = $request.GetResponse()
	$latest = $response.Headers['Location']
	$response.Close()
	$tag = if ($latest) { ($latest -split '/')[-1] } else { '' }
	if ($tag -notmatch '^v[0-9]') { throw "token-max: $releases has no release yet" }
	if ($tag -notmatch '^[0-9A-Za-z.+-]+$') { throw "token-max: unexpected release tag $tag" }

	$base = if ($env:XDG_CACHE_HOME) { $env:XDG_CACHE_HOME } else { Join-Path $HOME '.cache' }
	$cache = Join-Path (Join-Path $base 'token-max') 'run'
	$exe = Join-Path $cache "token-max-$tag-$target.exe"
	if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
		# Beside the cache, so the final move is a rename.
		$tmp = Join-Path $cache ('.download.' + [guid]::NewGuid())
		New-Item -ItemType Directory -Path $tmp | Out-Null
		try {
			# crabx's pipeline names each archive and the directory in it this way.
			$folder = "token-max-$target-$tag"
			$archive = "$folder.tgz"
			[Console]::Error.WriteLine("token-max: downloading $tag for $target")
			$tgz = Join-Path $tmp $archive
			Invoke-WebRequest -UseBasicParsing -Uri "$releases/download/$tag/$archive" -OutFile $tgz
			# Windows' own tar, from Windows 10 1803, rather than whichever a toolchain put first on
			# PATH.
			& (Join-Path $env:SystemRoot 'System32\tar.exe') -xzf $tgz -C $tmp "$folder/token-max.exe"
			if ($LASTEXITCODE) { throw "token-max: could not unpack $archive; nothing was run" }
			try {
				[IO.File]::Move((Join-Path (Join-Path $tmp $folder) 'token-max.exe'), $exe)
			} catch {
				# Another run placed the same verified release first, and may be running it.
				if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw }
			}
		} finally {
			Remove-Item -Recurse -Force -LiteralPath $tmp
		}
	}

	# Under Stop, Windows PowerShell turns doctor's redirected stderr into a terminating error.
	$ErrorActionPreference = 'Continue'
	& $exe doctor @args
} @args
