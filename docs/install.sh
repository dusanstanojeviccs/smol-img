#!/usr/bin/env bash
# Installs a prebuilt smol-img binary. No Rust/Cargo needed.
# Bash (Linux, macOS, Windows Git Bash):
#   curl -fsSL https://smol-img.com/install.sh | bash
# PowerShell (Windows x64):
#   & ([scriptblock]::Create((Invoke-RestMethod 'https://smol-img.com/install.sh')))
# Bash closes the quote on the next line. PowerShell treats the Bash preamble
# as a here-string until the Windows section, then skips Unix code with <# #>.
echo @'
' >/dev/null
set -euo pipefail
umask 022
fail() { printf 'smol-img: %s\n' "$*" >&2; exit 1; }
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*)
    script="$(mktemp --suffix=.ps1)"
    trap 'rm -f "$script"' EXIT
    tail -n +2 > "$script" <<'<#'
'@ > $null
# smol-img installer for Windows x64. Run from a normal PowerShell session.
& {
    $ErrorActionPreference = 'Stop'
    if ([Environment]::OSVersion.Platform -ne 'Win32NT' -or
        [Environment]::GetEnvironmentVariable('PROCESSOR_ARCHITECTURE','Machine') -ne 'AMD64') {
        throw 'This installer requires 64-bit Windows on an x64 PC.'
    }
    $systemDir = if ([Environment]::Is64BitProcess) { 'System32' } else { 'Sysnative' }
    $tar = Join-Path $env:SystemRoot "$systemDir\tar.exe"
    if (!(Test-Path -LiteralPath $tar)) { throw 'Windows tar.exe is required.' }

    $installDir = if ($env:SMOL_IMG_INSTALL_DIR) { $env:SMOL_IMG_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'smol-img\bin' }
    $temp = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
    $tag = $env:SMOL_IMG_VERSION
    if (!$tag -or $tag -eq 'latest') { $release = 'latest/download' }
    elseif ($tag -match '^v\d+\.\d+\.\d+([.-][A-Za-z0-9.-]+)?$') { $release = "download/$tag" }
    else { throw 'Invalid SMOL_IMG_VERSION' }

    $url = "https://github.com/dusanstanojeviccs/smol-img/releases/$release"
    $name = 'smol-img-x86_64-pc-windows-msvc'
    $archive = "$name.tar.gz"
    New-Item -ItemType Directory -Force $temp, $installDir | Out-Null

    try {
        $file = Join-Path $temp $archive
        if ($env:SMOL_IMG_RELEASE_DIR) {
            Copy-Item (Join-Path $env:SMOL_IMG_RELEASE_DIR $archive) $file
            $checks = Get-Content -Raw (Join-Path $env:SMOL_IMG_RELEASE_DIR 'checksums.txt')
        } else {
            Write-Host "Downloading smol-img for Windows x64..."
            Invoke-WebRequest -UseBasicParsing "$url/$archive" -OutFile $file
            $digestFile = Join-Path $temp 'checksums.txt'
            Invoke-WebRequest -UseBasicParsing "$url/checksums.txt" -OutFile $digestFile
            $checks = Get-Content -Raw -LiteralPath $digestFile
        }

        $entry = [regex]::Matches($checks, "(?m)^([a-fA-F0-9]{64})\s+\*?$([regex]::Escape($archive))\r?$")
        if ($entry.Count -ne 1 -or (Get-FileHash $file -Algorithm SHA256).Hash -ne $entry[0].Groups[1].Value) {
            throw 'Release checksum mismatch.'
        }

        $members = & $tar -tzf $file
        if ($LASTEXITCODE -ne 0 -or ($members | Where-Object { !$_.StartsWith("$name/") -or $_ -match '(^|/)\.\.(/|$)|[:\\]' })) {
            throw 'Invalid release archive.'
        }
        $types = & $tar -tvzf $file
        if ($LASTEXITCODE -ne 0 -or ($types | Where-Object { $_ -notmatch '^[-d]' })) {
            throw 'Unsupported archive member.'
        }

        & $tar -xzf $file -C $temp
        if ($LASTEXITCODE -ne 0) { throw 'Extraction failed.' }

        $destExe = Join-Path $installDir 'smol-img.exe'
        Copy-Item -Force (Join-Path $temp "$name\smol-img.exe") $destExe

        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $parts = if ($userPath) { $userPath -split ';' } else { @() }
        if ($parts -notcontains $installDir) {
            $newPath = if ($userPath) { "$userPath;$installDir" } else { $installDir }
            [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
            $env:Path = "$env:Path;$installDir"
            Write-Host "Added $installDir to your user PATH (restart your terminal if needed)."
        }

        Write-Host "Installed smol-img to $destExe"
        & $destExe --version
    } finally {
        Remove-Item -Recurse -Force -LiteralPath $temp -ErrorAction SilentlyContinue
    }
}
<#
    if [[ -t 2 && ! -t 0 ]]; then exec </dev/tty; fi
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$script")"
    exit $?
    ;;
esac

for cmd in curl tar uname mktemp awk; do
  command -v "$cmd" >/dev/null || fail "$cmd is required"
done

case "$(uname -s)" in
  Linux)  os=unknown-linux-musl ;;
  Darwin) os=apple-darwin ;;
  *)      fail 'Supported systems: Linux, macOS, and Windows x64' ;;
esac

case "$(uname -m)" in
  x86_64|amd64)  arch=x86_64 ;;
  aarch64|arm64) arch=aarch64 ;;
  *)             fail 'Supported CPUs: x86_64 and arm64' ;;
esac

target="${arch}-${os}"
version="${SMOL_IMG_VERSION:-latest}"
[[ "$version" == latest || "$version" =~ ^v[0-9]+\.[0-9]+\.[0-9]+([.-][A-Za-z0-9.-]+)?$ ]] || fail 'Invalid SMOL_IMG_VERSION'

repo="https://github.com/dusanstanojeviccs/smol-img"
if [[ -n "${SMOL_IMG_RELEASES_URL:-}" ]]; then
  base="${SMOL_IMG_RELEASES_URL%/}"
elif [[ "$version" == latest ]]; then
  base="${repo}/releases/latest/download"
else
  base="${repo}/releases/download/${version}"
fi

case "$base" in
  https://*|file://*) ;;
  *) fail 'Release downloads require HTTPS (file:// is supported for local testing)' ;;
esac

name="smol-img-${target}"
archive="${name}.tar.gz"
install_dir="${SMOL_IMG_INSTALL_DIR:-$HOME/.local/bin}"
staging="$(mktemp -d)"
trap 'rm -rf "$staging"' EXIT

fetch() {
  curl --fail --silent --show-error --location \
    --proto '=https,file' --proto-redir '=https' --retry 3 "$1" -o "$2"
}

printf 'Downloading smol-img for %s...\n' "$target"
fetch "$base/$archive" "$staging/$archive"
fetch "$base/checksums.txt" "$staging/checksums.txt"

expected="$(awk -v file="$archive" '{f=$2; sub(/^\*/, "", f); if (f==file) print $1}' "$staging/checksums.txt")"
[[ "$expected" =~ ^[a-fA-F0-9]{64}$ ]] || fail "No unique valid checksum for $archive"

if command -v sha256sum >/dev/null; then
  actual="$(sha256sum "$staging/$archive" | awk '{print $1}')"
elif command -v shasum >/dev/null; then
  actual="$(shasum -a 256 "$staging/$archive" | awk '{print $1}')"
else
  fail 'sha256sum or shasum is required'
fi
[[ "$actual" == "$expected" ]] || fail 'Checksum mismatch; nothing was installed'

tar -tzf "$staging/$archive" > "$staging/members"
awk -v root="$name" 'index($0, root "/") != 1 || $0 ~ /(^|\/)\.\.(\/|$)/ { bad=1 } END { exit bad }' "$staging/members" \
  || fail 'Unsafe archive path'
if tar -tvzf "$staging/$archive" | awk 'substr($0,1,1)!="d" && substr($0,1,1)!="-" { bad=1 } END { exit !bad }'; then
  fail 'Archive contains links or special files'
fi

tar -xzf "$staging/$archive" -C "$staging"
mkdir -p "$install_dir"
install -m 755 "$staging/$name/smol-img" "$install_dir/smol-img"

printf 'Installed smol-img to %s/smol-img\n' "$install_dir"
"$install_dir/smol-img" --version

case ":${PATH}:" in
  *":${install_dir}:"*) ;;
  *)
    printf '\nAdd %s to your PATH to run `smol-img` from anywhere:\n' "$install_dir"
    printf '  export PATH="%s:$PATH"\n' "$install_dir"
    ;;
esac
#>
