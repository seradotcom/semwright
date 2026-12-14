#!/usr/bin/env bash
# Builds the Node runtime that Semwright runs inside the Windows AppContainer sandbox.
#
# Official Node 22 releases ship libuv 1.51, which names every stdio pipe in the
# global pipe namespace. An AppContainer process may only create pipes under
# LOCAL\, so libuv's collision retry loop never ends and any child process
# (bundlers, browsers) hangs forever. libuv 1.53 fixes this upstream
# (libuv/libuv#5181); this script applies that exact change to the pinned Node
# release until an official Node release carries it.
#
# Usage: build.sh <output-directory>
set -euo pipefail

node_version='22.22.0'
source_sha256='5a4585d7f26bfb283267194b299243efea5ee6edd2fbf887825469b4ac94aece'
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="${1:?usage: build.sh <output-directory>}"
work="$(mktemp -d)"

curl -fsSL --retry 4 -o "$work/node.tar.gz" "https://nodejs.org/dist/v${node_version}/node-v${node_version}.tar.gz"
echo "${source_sha256}  $work/node.tar.gz" | sha256sum -c -
tar -xzf "$work/node.tar.gz" -C "$work"
source_root="$work/node-v${node_version}"
# The release tarball keeps this file's CRLF line endings; the patch is LF.
sed -i 's/\r$//' "$source_root/deps/uv/src/win/pipe.c"
(cd "$source_root" && git apply --verbose "$here/libuv-appcontainer-pipes.patch")
grep -q 'uv__is_appcontainer() ? "LOCAL' "$source_root/deps/uv/src/win/pipe.c"

(cd "$source_root" && MSYS_NO_PATHCONV=1 cmd.exe /d /c 'vcbuild.bat release x64 nosign openssl-no-asm nonpm nocorepack noetw')

mkdir -p "$out"
cp "$source_root/out/Release/node.exe" "$out/node.exe"
"$out/node.exe" -e "if (process.version !== 'v${node_version}') process.exit(1)"
sha256sum "$out/node.exe"
rm -rf "$work"
