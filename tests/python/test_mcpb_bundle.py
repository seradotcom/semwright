"""Claude Desktop bundle (.mcpb) builder tests; no native binaries required."""
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("build_mcpb", ROOT / "scripts/release/build_mcpb.py")
MCPB = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MCPB)


def make_bundle(root: Path, name: str, suffix: str = "") -> Path:
    bundle = root / name
    (bundle / "bin").mkdir(parents=True)
    for binary in MCPB.BINS:
        (bundle / "bin" / f"{binary}{suffix}").write_bytes(b"binary " + binary.encode())
    (bundle / "install.sh").write_text("#!/bin/sh\n")
    (bundle / "README.md").write_text("readme\n")
    lines = []
    for path in sorted(p for p in bundle.rglob("*") if p.is_file()):
        relative = path.relative_to(bundle).as_posix()
        lines.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {relative}\n")
    (bundle / "SHA256SUMS").write_text("".join(lines))
    return bundle


class McpbBundleTests(unittest.TestCase):
    def test_builds_binary_manifest_with_broker_autostart(self):
        with tempfile.TemporaryDirectory() as folder:
            bundle = make_bundle(Path(folder), "semwright-1.2.0-macos-arm64")
            target = MCPB.build(bundle, "darwin", Path(folder) / "out")
            self.assertEqual(target.name, "semwright-1.2.0-macos-arm64.mcpb")
            with zipfile.ZipFile(target) as archive:
                manifest = json.loads(archive.read("manifest.json"))
                names = set(archive.namelist())
                mode = archive.getinfo("server/bin/semwright-mcp").external_attr >> 16
            self.assertEqual(manifest["version"], "1.2.0")
            self.assertEqual(manifest["server"]["type"], "binary")
            self.assertEqual(manifest["server"]["mcp_config"]["args"], ["--start-broker"])
            self.assertEqual(manifest["compatibility"]["platforms"], ["darwin"])
            self.assertIn("server/bin/semwrightd", names)
            self.assertNotIn("server/install.sh", names)
            self.assertEqual(mode & 0o777, 0o755)

    def test_windows_entry_point_and_tamper_refusal(self):
        with tempfile.TemporaryDirectory() as folder:
            bundle = make_bundle(Path(folder), "semwright-1.2.0-windows-x86_64", ".exe")
            target = MCPB.build(bundle, "win32", Path(folder) / "out")
            with zipfile.ZipFile(target) as archive:
                manifest = json.loads(archive.read("manifest.json"))
            self.assertTrue(manifest["server"]["entry_point"].endswith("semwright-mcp.exe"))
            self.assertEqual(manifest["version"], "1.2.0")
            (bundle / "bin" / "semwrightd.exe").write_bytes(b"tampered")
            with self.assertRaises(ValueError):
                MCPB.build(bundle, "win32", Path(folder) / "out2")

    def test_rejects_unknown_bundle_names(self):
        with tempfile.TemporaryDirectory() as folder:
            bundle = make_bundle(Path(folder), "semwright-1.2.0-solaris")
            with self.assertRaises(ValueError):
                MCPB.build(bundle, "linux", Path(folder) / "out")


if __name__ == "__main__":
    unittest.main()
