#!/usr/bin/env python3
"""Build a Claude Desktop MCP Bundle (.mcpb) from one verified portable bundle.

The .mcpb embeds the complete, checksum-verified portable payload under
``server/`` (so macOS rpaths and the sibling broker/sandbox layout are kept)
and points Claude Desktop at ``server/bin/semwright-mcp --start-broker``. The
broker then starts on demand with the owner's config, creating the
observe-only one only when none exists. No policy is granted by the bundle.

Usage:
  build_mcpb.py --bundle-dir dist/semwright-1.1.0-macos-arm64 --platform darwin --output dist/
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from bundle_contract import BINS, verify_checksums  # noqa: E402

PLATFORMS = {"darwin": "", "linux": "", "win32": ".exe"}
# Installer helpers are meaningless inside an extension directory managed by the client.
EXCLUDED = re.compile(r"^(install\.sh|uninstall\.sh|manage-install\.sh|"
                      r"Install-Semwright\.ps1|Uninstall-Semwright\.ps1|Manage-Semwright\.ps1)$")
FIXED_TIME = (2026, 1, 1, 0, 0, 0)


def manifest(version: str, platform: str) -> dict:
    text = (ROOT / "packaging/mcpb/manifest.template.json").read_text(encoding="utf-8")
    text = (text.replace("@VERSION@", version)
                .replace("@PLATFORM@", platform)
                .replace("@MCP_BINARY@", "semwright-mcp" + PLATFORMS[platform]))
    return json.loads(text)


# Longest first, so "windows-x86_64" is never read as version "-windows" plus "x86_64".
SUFFIXES = ("windows-x86_64", "windows-arm64", "macos-arm64", "macos-x86_64", "x86_64", "aarch64")


def bundle_version(bundle: Path) -> str:
    name = bundle.name
    for suffix in SUFFIXES:
        if name.startswith("semwright-") and name.endswith("-" + suffix):
            version = name[len("semwright-"):-len(suffix) - 1]
            if re.fullmatch(r"\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.]+)?", version):
                return version
    raise ValueError(f"cannot read the version from bundle directory name: {name}")


def build(bundle: Path, platform: str, output: Path, icon: Path | None = None) -> Path:
    records = verify_checksums(bundle)
    suffix = PLATFORMS[platform]
    for binary in BINS:
        if f"bin/{binary}{suffix}" not in records:
            raise ValueError(f"bundle is missing bin/{binary}{suffix}")
    version = bundle_version(bundle)
    data = manifest(version, platform)
    if icon is not None:
        data["icon"] = "icon.png"
    output.mkdir(parents=True, exist_ok=True)
    target = output / f"{bundle.name}.mcpb"
    entries = sorted(name for name in records if not EXCLUDED.match(name))
    with zipfile.ZipFile(target, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        def add(name: str, payload: bytes, mode: int) -> None:
            info = zipfile.ZipInfo(name, FIXED_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.create_system = 3  # Unix, so permission bits are honored.
            info.external_attr = (0o100000 | mode) << 16
            archive.writestr(info, payload)

        add("manifest.json", (json.dumps(data, indent=2) + "\n").encode(), 0o644)
        if icon is not None:
            add("icon.png", icon.read_bytes(), 0o644)
        for name in entries:
            executable = name.startswith(("bin/", "Frameworks/"))
            add(f"server/{name}", (bundle / name).read_bytes(), 0o755 if executable else 0o644)
        # Keep the checksum record so the payload can be re-verified after extraction.
        kept = "".join(f"{records[name]}  {name}\n" for name in entries)
        add("server/SHA256SUMS", kept.encode(), 0o644)
    return target


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bundle-dir", type=Path, required=True)
    parser.add_argument("--platform", choices=sorted(PLATFORMS), required=True)
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    parser.add_argument("--icon", type=Path)
    args = parser.parse_args()
    print(build(args.bundle_dir, args.platform, args.output, args.icon))


if __name__ == "__main__":
    main()
