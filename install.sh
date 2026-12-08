#!/bin/sh
# Installer for appgallery-connect-mcp (Linux and macOS).
#
#   curl -fsSL https://codeload.github.com/filipov-dev/appgallery-connect-mcp/tar.gz/refs/heads/install | tar -xzO | sh
#   ... | tar -xzO | sh -s -- --version v0.2.0 --prefix "$HOME/.local"
#
# Downloads the release archive for this OS and CPU, verifies it against the
# release SHA256SUMS, and installs the `appgallery-connect-mcp` binary into
# ~/.local/bin (or <prefix>/bin, or --bin-dir). No sudo. Running it again
# updates the binary in place.
#
# The list of releases (archive links and checksums) is filled in by the
# release pipeline in the copy published on the `install` branch. A copy
# without the list (for example, from the main branch) downloads that branch
# to read it.
set -eu

REPO_URL="https://github.com/filipov-dev/appgallery-connect-mcp"
INSTALLER_URL="https://codeload.github.com/filipov-dev/appgallery-connect-mcp/tar.gz/refs/heads/install"
BIN_NAME="appgallery-connect-mcp"

# Release list: "<tag> <asset name> <sha256 or -> <url>" per line, newest
# release first. Filled in by the release pipeline; keep the markers.
# @@RELEASES_BEGIN@@
RELEASES='
v0.4.4 appgallery-connect-mcp-v0.4.4-macos-universal.tar.gz 8c72380d6422583c5c8ea385b3ce781167a043b407e0d4e43a259299f762dae8 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.4/appgallery-connect-mcp-v0.4.4-macos-universal.tar.gz
v0.4.4 appgallery-connect-mcp-v0.4.4-linux-x86_64.tar.gz 1c273fd1b83bd18d0ace1050ef8a80eaf9967a4a1da8cda974540e18c856e83e https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.4/appgallery-connect-mcp-v0.4.4-linux-x86_64.tar.gz
v0.4.4 appgallery-connect-mcp-v0.4.4-linux-aarch64.tar.gz 1f62e30a32fcc4ea4d7e7948edcc06c49b011af533246f820d3afcfc6269e0e1 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.4/appgallery-connect-mcp-v0.4.4-linux-aarch64.tar.gz
v0.4.4 SHA256SUMS - https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.4/SHA256SUMS
v0.4.3 appgallery-connect-mcp-v0.4.3-macos-universal.tar.gz 5f51f496d55fb362a63ccd36d34503e1f6d003732eb52ad56212a3f7dd9809b8 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.3/appgallery-connect-mcp-v0.4.3-macos-universal.tar.gz
v0.4.3 appgallery-connect-mcp-v0.4.3-linux-x86_64.tar.gz 3bf8f3955aa61f4db02aef1195143e3600befc45600c4b7cd85263aa324fc4ae https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.3/appgallery-connect-mcp-v0.4.3-linux-x86_64.tar.gz
v0.4.3 appgallery-connect-mcp-v0.4.3-linux-aarch64.tar.gz 117bcd83def4445894f5359c215aff5d687699c8943e8ca5de09c4c9122e8967 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.3/appgallery-connect-mcp-v0.4.3-linux-aarch64.tar.gz
v0.4.3 SHA256SUMS - https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.3/SHA256SUMS
v0.4.2 appgallery-connect-mcp-v0.4.2-macos-universal.tar.gz 74993dc7d4f8e624be117cc11c11414e8c00cf65eda58cd803157b613a670229 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.2/appgallery-connect-mcp-v0.4.2-macos-universal.tar.gz
v0.4.2 appgallery-connect-mcp-v0.4.2-linux-x86_64.tar.gz 53da105adcc61d2d20655ee8af026c712048b1a3524dbc4e862e5e13b3103131 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.2/appgallery-connect-mcp-v0.4.2-linux-x86_64.tar.gz
v0.4.2 appgallery-connect-mcp-v0.4.2-linux-aarch64.tar.gz 520d6f55b6b9babfa77b616ab8b0e88619daa4bbfcc621a5a064c313ba769f1a https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.2/appgallery-connect-mcp-v0.4.2-linux-aarch64.tar.gz
v0.4.2 SHA256SUMS - https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.2/SHA256SUMS
v0.4.0 appgallery-connect-mcp-v0.4.0-macos-universal.tar.gz 53d43c75b5c4a436c960a7d5fec5fef3b1d8a3fc7961e2c2eb967554b85b6886 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.0/appgallery-connect-mcp-v0.4.0-macos-universal.tar.gz
v0.4.0 appgallery-connect-mcp-v0.4.0-linux-x86_64.tar.gz 19e195f3af957752a2eb8ed3751f5b3b7f56f16a6c0c73923ac79e1d0639e18b https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.0/appgallery-connect-mcp-v0.4.0-linux-x86_64.tar.gz
v0.4.0 appgallery-connect-mcp-v0.4.0-linux-aarch64.tar.gz 7550e04a39f8b3f07c301b5eccd5815316710871b9d39e5de0d7b02fd0c523c4 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.0/appgallery-connect-mcp-v0.4.0-linux-aarch64.tar.gz
v0.4.0 SHA256SUMS - https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.4.0/SHA256SUMS
v0.3.3 appgallery-connect-mcp-v0.3.3-macos-universal.tar.gz 83732fb12144ff1fb2140c5b9e5f81fac4111a10708d9ed263184b92368d4b9a https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.3/appgallery-connect-mcp-v0.3.3-macos-universal.tar.gz
v0.3.3 appgallery-connect-mcp-v0.3.3-linux-x86_64.tar.gz ab23a279eb0355296aecdfed3ab26abf7ddc739e105690f046a4af464e62fa17 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.3/appgallery-connect-mcp-v0.3.3-linux-x86_64.tar.gz
v0.3.3 appgallery-connect-mcp-v0.3.3-linux-aarch64.tar.gz a6c8d0dcf46ade12f99ae5ae45c6c87060a22ac724830675e8fb5bcbc3ae7dab https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.3/appgallery-connect-mcp-v0.3.3-linux-aarch64.tar.gz
v0.3.3 SHA256SUMS - https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.3/SHA256SUMS
v0.3.2 appgallery-connect-mcp-v0.3.2-macos-universal.tar.gz a39eaf2b603e8f131c6f89a60071f9195db42bfb897e2ae768ed36c0e20ceee4 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.2/appgallery-connect-mcp-v0.3.2-macos-universal.tar.gz
v0.3.2 appgallery-connect-mcp-v0.3.2-linux-x86_64.tar.gz a7b86ed182400b0dd9a4b1b75400c9e38814ac10030d7d52bd986476979aebe6 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.2/appgallery-connect-mcp-v0.3.2-linux-x86_64.tar.gz
v0.3.2 appgallery-connect-mcp-v0.3.2-linux-aarch64.tar.gz 9aa6107012d5e161c0b60230c00750ecb05375b1cc15ab51b3f65acc61102193 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.2/appgallery-connect-mcp-v0.3.2-linux-aarch64.tar.gz
v0.3.2 SHA256SUMS - https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.2/SHA256SUMS
v0.3.1 appgallery-connect-mcp-v0.3.1-macos-universal.tar.gz ffebbdbee673db4a9213e5216ab15dc44639af86737a9af03dea54801631c562 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.1/appgallery-connect-mcp-v0.3.1-macos-universal.tar.gz
v0.3.1 appgallery-connect-mcp-v0.3.1-linux-x86_64.tar.gz 70f94ba921b1844d2bf5ab3c62e6ce57cadf8f9b6692a74f6040bd46155c29a6 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.1/appgallery-connect-mcp-v0.3.1-linux-x86_64.tar.gz
v0.3.1 appgallery-connect-mcp-v0.3.1-linux-aarch64.tar.gz cb2de9da2602dc73a9c84f401a6aaabdfc3480c97f0281a09ccc7ad0d21d1589 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.1/appgallery-connect-mcp-v0.3.1-linux-aarch64.tar.gz
v0.3.1 SHA256SUMS - https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.3.1/SHA256SUMS
v0.2.0 appgallery-connect-mcp-v0.2.0-macos-universal.tar.gz 0f009734f87274a004fc318e1cabb2ade800a8b0edb59118c3ac2d074e2b9a9c https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.2.0/appgallery-connect-mcp-v0.2.0-macos-universal.tar.gz
v0.2.0 appgallery-connect-mcp-v0.2.0-linux-x86_64.tar.gz cad59dcc7ea9effb29ad3ce3c8e6d8117bf6bf4015b7051d3bc79e7d12da9243 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.2.0/appgallery-connect-mcp-v0.2.0-linux-x86_64.tar.gz
v0.2.0 appgallery-connect-mcp-v0.2.0-linux-aarch64.tar.gz 7379976fb77d5db6b2355d6c522dbbe20f868ab320f1a959cdc1d6919da7ae08 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.2.0/appgallery-connect-mcp-v0.2.0-linux-aarch64.tar.gz
v0.2.0 SHA256SUMS - https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.2.0/SHA256SUMS
v0.1.0 appgallery-connect-mcp-v0.1.0-macos-universal.tar.gz 741588648b5ef5b9e3dbbee03f509f4b44dab5de064d890f3c5db38263d64d46 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.1.0/appgallery-connect-mcp-v0.1.0-macos-universal.tar.gz
v0.1.0 appgallery-connect-mcp-v0.1.0-linux-x86_64.tar.gz d2746fd347dbb7525cfcd73079ec2470802aa9ce269e2a73176dfda53098f275 https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.1.0/appgallery-connect-mcp-v0.1.0-linux-x86_64.tar.gz
v0.1.0 appgallery-connect-mcp-v0.1.0-linux-aarch64.tar.gz 3bebc40360132d0268701c3e5c2884edbcf34f2939f1fa11374bb458c9b6d62a https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.1.0/appgallery-connect-mcp-v0.1.0-linux-aarch64.tar.gz
v0.1.0 SHA256SUMS - https://github.com/filipov-dev/appgallery-connect-mcp/releases/download/v0.1.0/SHA256SUMS
'
# @@RELEASES_END@@

usage() {
  cat <<EOF
Install or update appgallery-connect-mcp.

Usage: install.sh [options]

Options:
  --version <vX.Y.Z>  Install this release instead of the latest one.
  --prefix <dir>      Install into <dir>/bin (default: \$HOME/.local).
  --bin-dir <dir>     Install into <dir> exactly (overrides --prefix).
  --force             Reinstall even if this version is already installed.
  --list              List the available releases and exit.
  -h, --help          Show this help.

With curl:
  curl -fsSL $INSTALLER_URL | tar -xzO | sh -s -- --version v0.2.0
EOF
}

say() { printf '%s\n' "$*" >&2; }
err() { say "error: $*"; exit 1; }

# Everything runs inside main(): a partially downloaded script does nothing,
# because sh reads the whole function before calling it.
main() {
  VERSION=""
  PREFIX=""
  BIN_DIR=""
  FORCE=0
  LIST=0
  while [ $# -gt 0 ]; do
    case "$1" in
      --version)
        [ $# -ge 2 ] || err "--version needs a value, for example --version v0.2.0"
        VERSION="$2"; shift 2 ;;
      --version=*) VERSION="${1#*=}"; shift ;;
      --prefix)
        [ $# -ge 2 ] || err "--prefix needs a directory"
        PREFIX="$2"; shift 2 ;;
      --prefix=*) PREFIX="${1#*=}"; shift ;;
      --bin-dir)
        [ $# -ge 2 ] || err "--bin-dir needs a directory"
        BIN_DIR="$2"; shift 2 ;;
      --bin-dir=*) BIN_DIR="${1#*=}"; shift ;;
      --force) FORCE=1; shift ;;
      --list) LIST=1; shift ;;
      -h | --help) usage; exit 0 ;;
      *) usage >&2; err "unknown option: $1" ;;
    esac
  done

  case "$VERSION" in
    "") ;;
    v*) ;;
    *) VERSION="v$VERSION" ;;
  esac
  if [ -n "$VERSION" ] && ! printf '%s' "$VERSION" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$'; then
    err "invalid version '$VERSION' (expected vX.Y.Z)"
  fi

  if [ -z "$BIN_DIR" ]; then
    if [ -n "$PREFIX" ]; then
      BIN_DIR="${PREFIX%/}/bin"
    else
      [ -n "${HOME:-}" ] || err "HOME is not set; pass --prefix or --bin-dir"
      BIN_DIR="$HOME/.local/bin"
    fi
  fi

  # --- Tools -------------------------------------------------------------------
  # Test hooks (used by the project's CI, not needed otherwise):
  # APPGALLERY_CONNECT_MCP_INSTALL_TEST=1 allows file:// links in the release list,
  # APPGALLERY_CONNECT_MCP_INSTALL_RELEASES=<file> replaces the release list.
  TEST_MODE="${APPGALLERY_CONNECT_MCP_INSTALL_TEST:-0}"
  TEST_RELEASES="${APPGALLERY_CONNECT_MCP_INSTALL_RELEASES:-}"

  if command -v curl >/dev/null 2>&1; then
    DOWNLOADER=curl
  elif command -v wget >/dev/null 2>&1; then
    DOWNLOADER=wget
  else
    err "curl or wget is required"
  fi
  # download <url> <file>: HTTPS only (redirects too, with curl).
  download() {
    case "$1" in
      https://*) ;;
      file://*)
        [ "$TEST_MODE" = 1 ] || return 1
        cp "${1#file://}" "$2"
        return
        ;;
      *) return 1 ;;
    esac
    if [ "$DOWNLOADER" = curl ]; then
      curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 3 \
        --connect-timeout 20 -o "$2" "$1"
    else
      wget -q -O "$2" "$1"
    fi
  }

  if command -v sha256sum >/dev/null 2>&1; then
    sha256_of() { sha256sum "$1" | cut -d' ' -f1; }
  elif command -v shasum >/dev/null 2>&1; then
    sha256_of() { shasum -a 256 "$1" | cut -d' ' -f1; }
  else
    err "sha256sum or shasum is required"
  fi
  command -v tar >/dev/null 2>&1 || err "tar is required"

  # --- Platform ----------------------------------------------------------------
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Linux)
      case "$arch" in
        x86_64 | amd64) PLATFORM="linux-x86_64" ;;
        aarch64 | arm64) PLATFORM="linux-aarch64" ;;
        *) err "unsupported CPU '$arch' on Linux (x86_64 and aarch64 are supported); build from source: $REPO_URL" ;;
      esac
      ;;
    Darwin)
      # One universal binary for Apple silicon and Intel.
      PLATFORM="macos-universal"
      ;;
    *) err "unsupported OS '$os' (Linux and macOS are supported); build from source: $REPO_URL" ;;
  esac

  WORK="$(mktemp -d 2>/dev/null || mktemp -d -t appgallery-connect-mcp)"
  trap 'rm -rf "$WORK"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  # --- Release list --------------------------------------------------------------
  if [ -n "$TEST_RELEASES" ]; then
    cp "$TEST_RELEASES" "$WORK/releases"
  elif [ -n "$RELEASES" ]; then
    printf '%s\n' "$RELEASES" > "$WORK/releases"
  else
    say "Fetching the release list..."
    download "$INSTALLER_URL" "$WORK/installer.tar.gz" \
      || err "cannot download the release list from $INSTALLER_URL"
    tar -xzOf "$WORK/installer.tar.gz" > "$WORK/installer.sh" \
      || err "cannot unpack the release list"
    sed -n '/^# @@RELEASES_BEGIN@@$/,/^# @@RELEASES_END@@$/p' "$WORK/installer.sh" > "$WORK/releases"
  fi
  # Only well-formed lines: tag, asset name, checksum, URL.
  grep -E '^v[0-9][^ ]* [^ ]+ ([0-9a-f]{64}|-) [^ ]+$' "$WORK/releases" > "$WORK/releases.ok" || true
  [ -s "$WORK/releases.ok" ] || err "the release list is empty; see $REPO_URL/releases"

  if [ "$LIST" -eq 1 ]; then
    cut -d' ' -f1 "$WORK/releases.ok" | uniq
    exit 0
  fi

  if [ -z "$VERSION" ]; then
    # The list is ordered newest first.
    VERSION="$(head -n1 "$WORK/releases.ok" | cut -d' ' -f1)"
  fi
  ARCHIVE="$BIN_NAME-$VERSION-$PLATFORM.tar.gz"

  # lookup <asset name> -> "<sha256> <url>"
  lookup() {
    awk -v t="$VERSION" -v n="$1" '$1 == t && $2 == n { print $3, $4; exit }' "$WORK/releases.ok"
  }
  archive_entry="$(lookup "$ARCHIVE")"
  if [ -z "$archive_entry" ]; then
    if ! cut -d' ' -f1 "$WORK/releases.ok" | grep -qx "$VERSION"; then
      err "release $VERSION is not available for installation. Available: $(cut -d' ' -f1 "$WORK/releases.ok" | uniq | tr '\n' ' ')"
    fi
    err "release $VERSION has no archive for $PLATFORM"
  fi
  archive_sha="${archive_entry%% *}"
  archive_url="${archive_entry#* }"
  sums_entry="$(lookup SHA256SUMS)"
  [ -n "$sums_entry" ] || err "release $VERSION has no SHA256SUMS"
  sums_url="${sums_entry#* }"

  # --- Already installed? ----------------------------------------------------------
  target="$BIN_DIR/$BIN_NAME"
  if [ "$FORCE" -eq 0 ] && [ -x "$target" ]; then
    current="$("$target" --version </dev/null 2>/dev/null | awk '{ print $2 }' || true)"
    if [ "v$current" = "$VERSION" ]; then
      say "$BIN_NAME $VERSION is already installed in $BIN_DIR (use --force to reinstall)."
      exit 0
    fi
  fi

  # --- Download and verify ---------------------------------------------------------
  say "Downloading $ARCHIVE..."
  download "$archive_url" "$WORK/$ARCHIVE" || err "download failed: $archive_url"
  download "$sums_url" "$WORK/SHA256SUMS" || err "download failed: $sums_url"

  expected="$(awk -v n="$ARCHIVE" '{ f = $2; sub(/^\*/, "", f) } f == n { print $1; exit }' "$WORK/SHA256SUMS")"
  [ -n "$expected" ] || err "SHA256SUMS of $VERSION has no entry for $ARCHIVE"
  actual="$(sha256_of "$WORK/$ARCHIVE")"
  if [ "$actual" != "$expected" ]; then
    err "checksum mismatch for $ARCHIVE: got $actual, SHA256SUMS has $expected"
  fi
  if [ "$archive_sha" != "-" ] && [ "$archive_sha" != "$expected" ]; then
    err "checksum of $ARCHIVE in SHA256SUMS does not match the release list"
  fi
  say "Checksum OK (sha256 $actual)."

  # --- Install ---------------------------------------------------------------------
  mkdir "$WORK/unpacked"
  tar -xzf "$WORK/$ARCHIVE" -C "$WORK/unpacked" || err "cannot unpack $ARCHIVE"
  binary="$WORK/unpacked/$BIN_NAME-$VERSION-$PLATFORM/$BIN_NAME"
  [ -f "$binary" ] || err "$ARCHIVE does not contain $BIN_NAME"
  chmod 0755 "$binary"
  "$binary" --version </dev/null >/dev/null 2>&1 || err "the downloaded binary does not run on this system ($os $arch)"

  mkdir -p "$BIN_DIR" || err "cannot create $BIN_DIR"
  # Copy next to the target and rename: the swap is atomic, and a running
  # server keeps its old binary.
  tmp_target="$BIN_DIR/.$BIN_NAME.tmp.$$"
  cp "$binary" "$tmp_target" || err "cannot write to $BIN_DIR (pass --prefix or --bin-dir)"
  chmod 0755 "$tmp_target"
  mv -f "$tmp_target" "$target" || { rm -f "$tmp_target"; err "cannot replace $target"; }

  say "Installed $("$target" --version </dev/null) to $target"

  # --- PATH ----------------------------------------------------------------------
  case ":${PATH:-}:" in
    *":$BIN_DIR:"* | *":${BIN_DIR%/}:"*)
      found="$(command -v "$BIN_NAME" 2>/dev/null || true)"
      if [ -n "$found" ] && [ "$found" != "$target" ]; then
        say "warning: '$BIN_NAME' in PATH resolves to $found, not $target."
      fi
      ;;
    *)
      say ""
      say "warning: $BIN_DIR is not in PATH. Add it and open a new terminal:"
      case "${SHELL:-}" in
        */zsh) say "  echo 'export PATH=\"$BIN_DIR:\$PATH\"' >> ~/.zshrc" ;;
        */bash)
          if [ "$os" = Darwin ]; then
            say "  echo 'export PATH=\"$BIN_DIR:\$PATH\"' >> ~/.bash_profile"
          else
            say "  echo 'export PATH=\"$BIN_DIR:\$PATH\"' >> ~/.bashrc"
          fi
          ;;
        */fish) say "  fish_add_path '$BIN_DIR'" ;;
        *) say "  echo 'export PATH=\"$BIN_DIR:\$PATH\"' >> ~/.profile" ;;
      esac
      ;;
  esac

  say ""
  say "Next: register the server in an MCP client, for example:"
  say "  $BIN_NAME connect claude-code"
}

main "$@"
