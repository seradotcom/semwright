"""The person's open Blender with the mcp-for-blender add-on in it, without a window.

The add-on is not changed. It normally runs its commands from a Blender timer, and timers do not run
without a window, so this file runs that timer. It also moves the person's lamp when told to.

    shared_blender.py -- HOUSE PORT ORDERS ADDON
"""
import importlib.util
import json
import os
import sys
import time
import types

import bpy

house, port, orders, addon = sys.argv[sys.argv.index("--") + 1:]


class Timers:
    def __init__(self):
        self.waiting = {}

    def register(self, function, first_interval=0.0, persistent=False):
        self.waiting[function] = time.monotonic() + first_interval

    def unregister(self, function):
        del self.waiting[function]

    def is_registered(self, function):
        return function in self.waiting

    def run(self):
        for function, due in list(self.waiting.items()):
            if time.monotonic() >= due and function in self.waiting:
                again = function()
                if again is None:
                    self.waiting.pop(function, None)
                else:
                    self.waiting[function] = time.monotonic() + again


class App:
    """bpy.app as it is in a Blender with a window."""

    background, timers = False, Timers()

    def __getattr__(self, name):
        return getattr(bpy.app, name)


class Windowed(types.ModuleType):
    app = App()

    def __getattr__(self, name):
        return getattr(bpy, name)


spec = importlib.util.spec_from_file_location("blender_mcp_addon", addon)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
module.bpy = Windowed("bpy")
bpy.ops.wm.open_mainfile(filepath=house)
bpy.context.preferences.filepaths.save_version = 0
server = module.BlenderMCPServer(port=int(port))
server.start()
print("SERVING", flush=True)
last = ""
while True:
    App.timers.run()
    text = open(orders).read() if os.path.exists(orders) else ""
    if text and text != last:
        last, order = text, json.loads(text)
        lamp = bpy.data.objects.get("Owner Lamp")
        if lamp:
            lamp.location = (order["x"], 0, 5)
        bpy.ops.wm.save_mainfile()
        open(order["done"], "w").close()
    time.sleep(0.02)
