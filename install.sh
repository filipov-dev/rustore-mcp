#!/bin/sh
# Installer for rustore-mcp (Linux and macOS).
#
#   curl -fsSL https://codeload.github.com/filipov-dev/rustore-mcp/tar.gz/refs/heads/install | tar -xzO | sh
#   ... | tar -xzO | sh -s -- --version v0.1.0 --prefix "$HOME/.local"
#
# Downloads the release archive for this OS and CPU, verifies it against the
# release SHA256SUMS, and installs the `rustore-mcp` binary into
# ~/.local/bin (or <prefix>/bin, or --bin-dir). No sudo. Running it again
# updates the binary in place.
#
# The list of releases (archive links and checksums) is filled in by the
# release pipeline in the copy published on the `install` branch. A copy
# without the list (for example, from the main branch) downloads that branch
# to read it.
set -eu

REPO_URL="https://github.com/filipov-dev/rustore-mcp"
INSTALLER_URL="https://codeload.github.com/filipov-dev/rustore-mcp/tar.gz/refs/heads/install"
BIN_NAME="rustore-mcp"

# Release list: "<tag> <asset name> <sha256 or -> <url>" per line, newest
# release first. Filled in by the release pipeline; keep the markers.
# @@RELEASES_BEGIN@@
RELEASES='
v0.4.2 rustore-mcp-v0.4.2-macos-universal.tar.gz 1fca403f33233cbba3c5fbb5330fd3908b1056bcfb46e14fcdb6ca2ea1eb04b0 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.2/rustore-mcp-v0.4.2-macos-universal.tar.gz
v0.4.2 rustore-mcp-v0.4.2-linux-x86_64.tar.gz e913d5c52bc09b603a1160d5bd50592f95d0ea17cd94acb0fc8e66d8dfa9d5dd https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.2/rustore-mcp-v0.4.2-linux-x86_64.tar.gz
v0.4.2 rustore-mcp-v0.4.2-linux-aarch64.tar.gz 1caf2c253bfceed2452dfdfc728daa8ae46ddf9f69995f0bfd659469486421a5 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.2/rustore-mcp-v0.4.2-linux-aarch64.tar.gz
v0.4.2 SHA256SUMS - https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.2/SHA256SUMS
v0.4.1 rustore-mcp-v0.4.1-macos-universal.tar.gz 6063ee4390709c1579f2cd84b07f07a3051db1c83ef928da9af68b2a7f8d24ad https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.1/rustore-mcp-v0.4.1-macos-universal.tar.gz
v0.4.1 rustore-mcp-v0.4.1-linux-x86_64.tar.gz ea2b82ee75404532a2ef718431eb73dbe8b297cfe04583f7c7dbabaecf960bbb https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.1/rustore-mcp-v0.4.1-linux-x86_64.tar.gz
v0.4.1 rustore-mcp-v0.4.1-linux-aarch64.tar.gz fbe74ebb5ad9134874f0e6fe8e11af1c6771e2ae4d2d6f7da321ff0fff51f83c https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.1/rustore-mcp-v0.4.1-linux-aarch64.tar.gz
v0.4.1 SHA256SUMS - https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.1/SHA256SUMS
v0.4.0 rustore-mcp-v0.4.0-macos-universal.tar.gz d32a2c6925ee3a56234cba3be5070caa6da84da4b22eb7f4347e6ee302144a6a https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.0/rustore-mcp-v0.4.0-macos-universal.tar.gz
v0.4.0 rustore-mcp-v0.4.0-linux-x86_64.tar.gz cf1f078b5aaa1356a6533bfb8423d836998005f8f1edb091c14da69f4019b88c https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.0/rustore-mcp-v0.4.0-linux-x86_64.tar.gz
v0.4.0 rustore-mcp-v0.4.0-linux-aarch64.tar.gz 6a2e64bc83b52fd7d54a7987048081b13e58f71f0ee0a894c08fda53c26399cb https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.0/rustore-mcp-v0.4.0-linux-aarch64.tar.gz
v0.4.0 SHA256SUMS - https://github.com/filipov-dev/rustore-mcp/releases/download/v0.4.0/SHA256SUMS
v0.3.2 rustore-mcp-v0.3.2-macos-universal.tar.gz 91cfac8e2919f23873d04dc878f6656074c9370520da4194ba3fc097fd298d19 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.2/rustore-mcp-v0.3.2-macos-universal.tar.gz
v0.3.2 rustore-mcp-v0.3.2-linux-x86_64.tar.gz e478c1ab81796742a60a6deefa590d217d41593dc81f3326fd0b18fff7529301 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.2/rustore-mcp-v0.3.2-linux-x86_64.tar.gz
v0.3.2 rustore-mcp-v0.3.2-linux-aarch64.tar.gz 22b943613ae0a40472816bdf947aaed1232633d5e465e10f68d8e10ae29b27cc https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.2/rustore-mcp-v0.3.2-linux-aarch64.tar.gz
v0.3.2 SHA256SUMS - https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.2/SHA256SUMS
v0.3.1 rustore-mcp-v0.3.1-macos-universal.tar.gz 796e565ac20204ad4eb2a5f3dac08b204e807b1aaf856cf556186a51999ffde6 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.1/rustore-mcp-v0.3.1-macos-universal.tar.gz
v0.3.1 rustore-mcp-v0.3.1-linux-x86_64.tar.gz 12e98114275e437856828e8ef6bde88e7b7042653a41eca46f763fa8f50ba1df https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.1/rustore-mcp-v0.3.1-linux-x86_64.tar.gz
v0.3.1 rustore-mcp-v0.3.1-linux-aarch64.tar.gz 61cded58d662f46631efbeff0869e07889cdd47c9b819de2ab640ecef92d2de1 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.1/rustore-mcp-v0.3.1-linux-aarch64.tar.gz
v0.3.1 SHA256SUMS - https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.1/SHA256SUMS
v0.3.0 rustore-mcp-v0.3.0-macos-universal.tar.gz cdd1f0cfca2a608336e98bcabea8072d6b6a0606836db5f32eb86dc3eac53f81 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.0/rustore-mcp-v0.3.0-macos-universal.tar.gz
v0.3.0 rustore-mcp-v0.3.0-linux-x86_64.tar.gz ecda7fda610b91824902231420a3a5644904301af93b39176526234274220bd7 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.0/rustore-mcp-v0.3.0-linux-x86_64.tar.gz
v0.3.0 rustore-mcp-v0.3.0-linux-aarch64.tar.gz 35b4008b68a1f4df9232174f7f27e5426b35a17a57601cbd92e733e58165dc07 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.0/rustore-mcp-v0.3.0-linux-aarch64.tar.gz
v0.3.0 SHA256SUMS - https://github.com/filipov-dev/rustore-mcp/releases/download/v0.3.0/SHA256SUMS
v0.2.0 rustore-mcp-v0.2.0-macos-universal.tar.gz 22fbab51615709a06915acaf5b4314e515843f56ccead8f478d4cde86a4e5b3f https://github.com/filipov-dev/rustore-mcp/releases/download/v0.2.0/rustore-mcp-v0.2.0-macos-universal.tar.gz
v0.2.0 rustore-mcp-v0.2.0-linux-x86_64.tar.gz a1c622a7fafa6c73d2bc9860d4452c80424ed60377c7ecd278072804246158a2 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.2.0/rustore-mcp-v0.2.0-linux-x86_64.tar.gz
v0.2.0 rustore-mcp-v0.2.0-linux-aarch64.tar.gz a8b52c3ed1a7bbda725c26d26f4e9c71555e4266b54df9376c067fafe1a3a9a7 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.2.0/rustore-mcp-v0.2.0-linux-aarch64.tar.gz
v0.2.0 SHA256SUMS - https://github.com/filipov-dev/rustore-mcp/releases/download/v0.2.0/SHA256SUMS
v0.1.0 rustore-mcp-v0.1.0-macos-universal.tar.gz 05c67ebeab3a4bfa9a23d5b07404292bcf814f7b1466bdb811ba8684d08b4aac https://github.com/filipov-dev/rustore-mcp/releases/download/v0.1.0/rustore-mcp-v0.1.0-macos-universal.tar.gz
v0.1.0 rustore-mcp-v0.1.0-linux-x86_64.tar.gz 0959372431bbd6bd7da385aa47f0f66005f8f10d6b60731c09c4e6d2f7c4b90f https://github.com/filipov-dev/rustore-mcp/releases/download/v0.1.0/rustore-mcp-v0.1.0-linux-x86_64.tar.gz
v0.1.0 rustore-mcp-v0.1.0-linux-aarch64.tar.gz 6913c46a2ea1ddc73c9ddd24b58fd9ec30d82d1e8fe758e59b6f85725832aaf3 https://github.com/filipov-dev/rustore-mcp/releases/download/v0.1.0/rustore-mcp-v0.1.0-linux-aarch64.tar.gz
v0.1.0 SHA256SUMS - https://github.com/filipov-dev/rustore-mcp/releases/download/v0.1.0/SHA256SUMS
'
# @@RELEASES_END@@

usage() {
  cat <<EOF
Install or update rustore-mcp.

Usage: install.sh [options]

Options:
  --version <vX.Y.Z>  Install this release instead of the latest one.
  --prefix <dir>      Install into <dir>/bin (default: \$HOME/.local).
  --bin-dir <dir>     Install into <dir> exactly (overrides --prefix).
  --force             Reinstall even if this version is already installed.
  --list              List the available releases and exit.
  -h, --help          Show this help.

With curl:
  curl -fsSL $INSTALLER_URL | tar -xzO | sh -s -- --version v0.1.0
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
        [ $# -ge 2 ] || err "--version needs a value, for example --version v0.1.0"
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
  # RUSTORE_MCP_INSTALL_TEST=1 allows file:// links in the release list,
  # RUSTORE_MCP_INSTALL_RELEASES=<file> replaces the release list.
  TEST_MODE="${RUSTORE_MCP_INSTALL_TEST:-0}"
  TEST_RELEASES="${RUSTORE_MCP_INSTALL_RELEASES:-}"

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

  WORK="$(mktemp -d 2>/dev/null || mktemp -d -t rustore-mcp)"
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
