"""Whether a project would still open after a save over it."""
import json
import os

from .validation import CommandError


class StillOpens:
    """A scene can take a second to save and still be too heavy for any Blender to open. So a second
    Blender, with the limits of this one, opens a copy before the save and plays the scenes that
    are not as they were. This one cannot start programs: it answers `SECOND_BLENDER`, the session
    runner tries the file named in `opens-again.json` and sends back what happened, and that gets
    the answer to the question.
    """

    SECOND_BLENDER = {"second_blender": True}

    def __init__(self, bpy, commands, parts, folder):
        self.bpy = bpy
        self.commands = commands
        self.parts = parts
        self.folder = folder
        self.copy = os.path.join(folder, "opens-again.blend")
        self.target = None
        self.trying = None
        self.scenes = None
        self.document_opened()

    def document_opened(self):
        # The files that were too much for that Blender before a save over them.
        self.beyond = set()
        self.all_played = False

    def ask(self, path, replace=False):
        target = self.commands.workspace.path(path, ".blend")
        if not os.path.lexists(target):
            return {"still_opens": "yes"}
        # Nobody has to wait, or answer a question, for a save that is refused anyway.
        self.commands.check_replace(target, replace)
        self.target, self.scenes = target, None
        # The scenes that are as they were need no second look, once they were played or when the
        # file already holds them.
        key = self.commands.seen.key
        if self.all_played or key(target) == key(self.bpy.data.filepath):
            self.scenes = self.parts.altered_scenes()
        try:
            self.commands.write_copy(self.copy)
            return self._try(self.copy)
        except (CommandError, OSError, RuntimeError):
            return {"still_opens": "unknown"}

    def _try(self, path):
        with open(os.path.join(self.folder, "opens-again.json"), "w", encoding="utf-8") as file:
            json.dump({"path": path, "scenes": self.scenes}, file)
        self.trying = path
        return self.SECOND_BLENDER

    def tried(self, result):
        path, self.trying = self.trying, None
        if path == self.copy:
            os.unlink(self.copy)
            if result == "opened":
                self.all_played |= self.scenes is None
                self.parts.altered = set()
                return {"still_opens": "yes"}
            if result == "failed" and self.target not in self.beyond:
                return self._try(self.target)
            return {"still_opens": "unknown"}
        if result == "failed":
            # Its owner may have a larger computer, so this does not make the save harmless.
            self.beyond.add(self.target)
        return {"still_opens": "no" if result == "opened" else "unknown"}
