#!/usr/bin/env bash
# Download a pinned Blender release archive and accept it only if its SHA-256 matches.
#
# The official host intermittently answers 403 to hosted runners. Official Blender mirrors
# serve the same bytes, so trying them in order is safe: the pinned digest, not the host,
# decides what is accepted.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: fetch-blender.sh RELEASE_PATH SHA256 OUTPUT" >&2
  echo "  RELEASE_PATH example: Blender4.5/blender-4.5.14-linux-x64.tar.xz" >&2
  exit 2
fi
release_path=$1
expected=$2
output=$3

if [[ ! $release_path =~ ^Blender[0-9.]+/blender-[0-9.]+-(linux-x64\.tar\.xz|windows-x64\.zip)$ ]]; then
  echo "fetch-blender: unexpected release path: $release_path" >&2
  exit 2
fi
if [[ ! $expected =~ ^[0-9a-f]{64}$ ]]; then
  echo "fetch-blender: SHA-256 must be 64 lowercase hex characters" >&2
  exit 2
fi

hosts=(
  https://download.blender.org/release
  https://mirrors.ocf.berkeley.edu/blender/release
  https://mirror.clarkson.edu/blender/release
  https://ftp.nluug.nl/pub/graphics/blender/release
  https://ftp.halifax.rwth-aachen.de/blender/release
)

for host in "${hosts[@]}"; do
  url="$host/$release_path"
  rm -f "$output"
  if curl --fail --location --proto '=https' --tlsv1.2 --connect-timeout 30 \
    --retry 3 --retry-all-errors --retry-delay 10 --output "$output" "$url"; then
    if echo "$expected  $output" | sha256sum --check --status -; then
      echo "fetch-blender: verified $release_path from $host"
      exit 0
    fi
    echo "fetch-blender: digest mismatch from $host; trying the next mirror" >&2
  else
    echo "fetch-blender: download failed from $host; trying the next mirror" >&2
  fi
done
rm -f "$output"
echo "fetch-blender: no host served $release_path with the pinned digest" >&2
exit 1
