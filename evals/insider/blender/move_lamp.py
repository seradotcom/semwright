"""The person, in their own Blender: open the house, move their lamp, save. `move_lamp.py -- HOUSE X`"""
import os
import sys

import bpy

house, x = sys.argv[sys.argv.index("--") + 1:]
while True:
    before = os.stat(house).st_mtime_ns
    bpy.ops.wm.open_mainfile(filepath=house)
    bpy.data.objects["Owner Lamp"].location = (float(x), 0, 5)
    if os.stat(house).st_mtime_ns == before:
        break
bpy.context.preferences.filepaths.save_version = 0
bpy.ops.wm.save_mainfile()
