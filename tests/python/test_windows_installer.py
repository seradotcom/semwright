"""Run the hosted Windows installer against a stand-in semwright.exe.

The stand-in reports the requested version, so the installer skips the download and goes
straight to `semwright setup`; no release asset or network access is involved.
"""

import ctypes
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
INSTALLER = ROOT / "scripts/install/install.ps1"
VERSION = "9.9.9-test"

STAND_IN = r"""
public static class Program {
    // A field, not a literal, so the compiler does not warn about unreachable code.
    static int SetupExit = @SETUP_EXIT@;

    public static int Main(string[] args) {
        string command = args.Length > 0 ? args[0] : "";
        if (command == "--version") { System.Console.WriteLine("semwright @VERSION@"); return 0; }
        // Exit code only: Windows PowerShell 5.1 can turn redirected stderr into an error,
        // which the installer's console run would not see.
        if (command == "setup") { return SetupExit; }
        if (command == "connect") { return 0; }
        return 2;
    }
}
"""


def is_elevated():
    return bool(ctypes.windll.shell32.IsUserAnAdmin())


@unittest.skipUnless(os.name == "nt", "Windows installer contract")
class WindowsInstallerTests(unittest.TestCase):
    def install(self, *, setup_exit):
        with tempfile.TemporaryDirectory(prefix="semwright-installer-test-") as directory:
            root = Path(directory)
            local = root / "local"
            bin_dir = local / "Programs" / "Semwright" / "bin"
            bin_dir.mkdir(parents=True)
            source = root / "Program.cs"
            source.write_text(STAND_IN.replace("@VERSION@", VERSION)
                              .replace("@SETUP_EXIT@", str(setup_exit)))
            subprocess.run(
                ["powershell", "-NoProfile", "-NonInteractive", "-Command",
                 f"Add-Type -OutputType ConsoleApplication -OutputAssembly '{bin_dir / 'semwright.exe'}' "
                 f"-TypeDefinition ([IO.File]::ReadAllText('{source}'))"],
                check=True, timeout=120,
            )

            log, done = root / "install.log", root / "install.done"
            # Same entry point as the documented `irm .../install.ps1 | iex`.
            runner = root / "run.ps1"
            runner.write_text(
                f"$env:LOCALAPPDATA = '{local}'\n"
                f"$env:SEMWRIGHT_VERSION = '{VERSION}'\n"
                "$env:SEMWRIGHT_NO_CONNECT = '1'\n"
                f"try {{ Get-Content -Raw -LiteralPath '{INSTALLER}' | Invoke-Expression *> '{log}'; $code = 0 }}\n"
                f"catch {{ $_ | Out-File -Append -LiteralPath '{log}'; $code = 1 }}\n"
                f"Set-Content -LiteralPath '{done}' -Value $code\n",
                encoding="utf-8-sig",
            )
            command = ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(runner)]
            if is_elevated():
                # The installer refuses an elevated shell, and CI runners are elevated.
                subprocess.run(["runas", "/trustlevel:0x20000", subprocess.list2cmdline(command)],
                               check=True, timeout=30)
            else:
                subprocess.run(command, check=True, timeout=120)
            deadline = time.monotonic() + 120
            while not done.exists() and time.monotonic() < deadline:
                time.sleep(0.5)
            self.assertTrue(done.exists(), "installer did not finish")
            time.sleep(0.5)
            # Windows PowerShell 5.1 writes redirected output as UTF-16.
            return int(done.read_text(encoding="utf-8-sig").strip()), log.read_text(encoding="utf-16")

    def test_failed_setup_stops_the_installer(self):
        code, output = self.install(setup_exit=3)
        self.assertEqual(code, 1, output)
        self.assertIn("semwright setup failed", output)
        self.assertNotIn("Created the observe-only configuration", output)
        self.assertNotIn("Semwright is ready", output)

    def test_successful_setup_reports_ready(self):
        code, output = self.install(setup_exit=0)
        self.assertEqual(code, 0, output)
        self.assertIn("Created the observe-only configuration", output)
        self.assertIn("Semwright is ready", output)


if __name__ == "__main__":
    unittest.main()
