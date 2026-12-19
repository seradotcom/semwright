"""Start one eval arm inside Blender.

Run as `blender --background --factory-startup --disable-autoexec --python launcher.py -- ...` or with
any Python that can `import bpy`. Arguments after `--`:

    <arm> <start.blend> <socket> <workspace> <runtime>

arm `semwright` opens the start file and hands control to the driver's own bridge.py, unchanged, as
the Rust driver does. arm `plain` opens the start file and serves the plain agent's tools
(plain_server.py). Both serve one request per connection on a Unix socket until killed.
"""
import runpy
import sys
from pathlib import Path

import bpy

marker = sys.argv.index("--")
arm, start, socket_path, workspace, runtime = sys.argv[marker + 1:marker + 6]
result = bpy.ops.wm.open_mainfile(filepath=start, load_ui=False)
if "FINISHED" not in result:
    raise SystemExit(f"could not open {start}")

if arm == "semwright":
    sys.argv = [str(Path(runtime) / "bridge.py"), "--", socket_path, workspace, runtime]
    runpy.run_path(str(Path(runtime) / "bridge.py"), run_name="__main__")
elif arm == "plain":
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import plain_server

    plain_server.serve(socket_path, workspace)
else:
    raise SystemExit(f"unknown arm {arm}")
