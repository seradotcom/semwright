#!/bin/sh
# Semwright one-command installer for Linux and macOS.
#
#   curl -fsSL https://semwright.com/install.sh | sh
#
# What it does, in order, and nothing else:
#   1. picks the release bundle for this OS/CPU from GitHub Releases;
#   2. checks it against the release SHA256SUMS before extracting anything (integrity of
#      the download, not proof of publisher identity);
#   3. runs the bundle's own receipt-checked installer into ~/.local/share/semwright
#      (per user, no sudo). On macOS an install left by an earlier version in
#      ~/Library/Application Support/Semwright, which is also the broker's state
#      folder, is removed once the AI apps point at the new one; its configuration
#      and history are kept;
#   4. runs `semwright setup` (observe-only config, never overwrites);
#   5. registers Semwright in the MCP clients it finds (`semwright connect --detected`).
#
# It never uses sudo, never edits PATH or shell profiles, never installs a
# system service and never grants desktop or application permissions. The MCP
# entry starts the broker on demand with the observe-only policy.
#
# Environment:
#   SEMWRIGHT_VERSION=1.2.3     install this version instead of the latest release
#   SEMWRIGHT_NO_CONNECT=1      skip step 5
#   SEMWRIGHT_REPO=owner/name   release source (default seradotcom/semwright)
set -eu
umask 077

REPO=${SEMWRIGHT_REPO:-seradotcom/semwright}
say() { printf '%s\n' "$*"; }
fail() { printf 'Semwright installer: %s\n' "$*" >&2; exit 1; }

# Everything runs from main, called on the last line, so a truncated download
# (curl | sh cut off mid-way) defines nothing and executes nothing.
main() {
  [ "$(id -u)" != 0 ] || fail "run as your normal user, not root or sudo."
  command -v tar >/dev/null 2>&1 || fail "tar is required."
  if command -v curl >/dev/null 2>&1; then
    fetch() { curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$2" "$1"; }
    fetch_text() { curl --proto '=https' --tlsv1.2 -fsSL --retry 3 "$1"; }
  elif command -v wget >/dev/null 2>&1; then
    fetch() { wget --https-only -q -O "$2" "$1"; }
    fetch_text() { wget --https-only -q -O - "$1"; }
  else
    fail "curl or wget is required."
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | cut -d ' ' -f1; }
  elif command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | cut -d ' ' -f1; }
  else
    fail "sha256sum or shasum is required."
  fi

  os=$(uname -s)
  cpu=$(uname -m)
  case "$cpu" in
    x86_64 | amd64) cpu=x86_64 ;;
    aarch64 | arm64) cpu=arm64 ;;
    *) fail "unsupported CPU: $cpu" ;;
  esac
  # Program files only, apart from the broker's runtime, state and configuration folders.
  home=$(cd "$HOME" && pwd -P) || fail "HOME is not accessible."
  prefix="$home/.local/share/semwright"
  legacy=""
  case "$os" in
    Linux)
      [ "$cpu" = arm64 ] && cpu=aarch64
      suffix=$cpu
      ;;
    Darwin)
      suffix="macos-$cpu"
      # Earlier versions installed into the folder the broker uses for state and configuration.
      [ -f "$home/Library/Application Support/Semwright/.semwright-install-receipt" ] &&
        legacy="$home/Library/Application Support/Semwright"
      ;;
    *) fail "unsupported OS: $os (on Windows use install.ps1)" ;;
  esac

  version=${SEMWRIGHT_VERSION:-}
  if [ -z "$version" ]; then
    version=$(fetch_text "https://api.github.com/repos/$REPO/releases/latest" |
      sed -n 's/^[[:space:]]*"tag_name":[[:space:]]*"v\{0,1\}\([^"]*\)".*/\1/p' | head -n 1)
    [ -n "$version" ] || fail "could not find the latest release; set SEMWRIGHT_VERSION."
  fi
  case "$version" in
    *[!0-9A-Za-z.+-]* | "") fail "invalid version: $version" ;;
  esac
  version=${version#v}

  bin="$prefix/bin"

  # Stops only this installation's own broker, then removes only unchanged
  # receipt-owned files (the uninstaller refuses otherwise).
  remove_receipt_install() {
    if command -v pgrep >/dev/null 2>&1; then
      for pid in $(pgrep -u "$(id -u)" -f "^$1/bin/semwrightd( |\$)" 2>/dev/null || true); do
        kill "$pid" 2>/dev/null || true
      done
      sleep 1
    fi
    bash "$1/uninstall.sh" >/dev/null
  }
  installed=""
  if [ -x "$bin/semwright" ]; then
    installed=$("$bin/semwright" --version 2>/dev/null | awk '{print $NF}') || installed=""
  fi

  if [ "$installed" = "$version" ]; then
    say "Semwright $version is already installed in $prefix."
  else
    asset="semwright-$version-$suffix.tar.gz"
    base="https://github.com/$REPO/releases/download/v$version"
    work=$(mktemp -d "${TMPDIR:-/tmp}/semwright-install.XXXXXX")
    trap 'rm -rf "$work"' EXIT INT TERM
    say "Downloading Semwright $version for $os $cpu..."
    fetch "$base/SHA256SUMS" "$work/SHA256SUMS" || fail "could not download SHA256SUMS."
    fetch "$base/$asset" "$work/$asset" || fail "could not download $asset."
    expected=$(awk -v name="$asset" '$2 == name || $2 == "*" name {print $1}' "$work/SHA256SUMS" | head -n 1)
    [ -n "$expected" ] || fail "$asset is not listed in SHA256SUMS."
    actual=$(sha256 "$work/$asset")
    [ "$actual" = "$expected" ] || fail "checksum mismatch for $asset; nothing was installed."
    say "Download integrity checked (SHA-256 $actual)."
    mkdir "$work/x"
    tar -xzf "$work/$asset" -C "$work/x" --no-same-owner
    bundle=$(find "$work/x" -mindepth 1 -maxdepth 1 -type d | head -n 1)
    if [ -z "$bundle" ] || [ ! -f "$bundle/install.sh" ]; then fail "unexpected bundle layout."; fi

    if [ -e "$prefix" ]; then
      [ -x "$prefix/uninstall.sh" ] || fail "$prefix exists but is not a Semwright install; move it away and retry."
      say "Upgrading from ${installed:-an unknown version}..."
      remove_receipt_install "$prefix" || fail "the previous install was modified; review $prefix and retry."
      [ ! -e "$prefix" ] || fail "$prefix still holds files that are not part of Semwright; move them away and retry."
    fi
    bash "$bundle/install.sh" --prefix "$prefix" >/dev/null
    say "Installed in $prefix."
  fi

  "$bin/semwright" setup >/dev/null
  say "Created the observe-only configuration (existing files were kept)."

  connected=no
  if [ "${SEMWRIGHT_NO_CONNECT:-}" != 1 ]; then
    if "$bin/semwright" connect --help >/dev/null 2>&1; then
      say ""
      say "Connecting the AI apps found on this computer:"
      if "$bin/semwright" connect --detected; then connected=yes; fi
    else
      say "Semwright $version cannot edit MCP clients yet. Follow these steps:"
      "$bin/semwright" setup
    fi
  fi

  if [ -n "$legacy" ]; then
    # Only once the AI apps point at the new location; otherwise they would lose Semwright.
    if [ "$connected" = yes ]; then
      if remove_receipt_install "$legacy"; then
        say "Removed the previous program files from $legacy (configuration and history were kept)."
      else
        say "The previous install in $legacy was modified, so it was left in place."
      fi
    else
      say "The previous install in $legacy was kept because your AI apps may still use it."
      say "Remove it later with: \"$legacy/uninstall.sh\""
    fi
  fi

  say ""
  say "Semwright is ready."
  [ "$connected" = yes ] && say "Restart your AI app, then ask it: \"Use Semwright to check what it can do on this computer.\""
  "$bin/semwright" connect --help >/dev/null 2>&1 && say "Connect another app later: \"$bin/semwright\" connect --help"
  say "No permissions were granted. Semwright starts in observe-only mode."
  say "Uninstall: \"$prefix/uninstall.sh\""
}

main "$@"
