"""Render the movement of the scene as numbered pictures, and join such pictures into a video."""
import contextlib
import os
import re
import secrets
import stat
import struct
import time

from .animation import Playing, frame_range
from .commands import FileRefusal, file_digest, publish_new
from .semantic import SemanticError, _finite
from .validation import CommandError

MAX_PICTURES = 20_000
MAX_VIDEO_BYTES = 4 * 1024 * 1024 * 1024
STEM = re.compile(r"[A-Za-z0-9][A-Za-z0-9_-]{0,63}")
CONTAINERS = {".mp4": ("MPEG4", "H264", "AAC"), ".webm": ("WEBM", "WEBM", "OPUS")}
QUALITIES = {"HIGH": "HIGH", "MEDIUM": "MEDIUM", "LOW": "LOW", "LOSSLESS": "LOSSLESS"}
# The pictures left when there is no time for another one have to leave room for the answer.
REPLY_SECONDS = 5.0


class Film:
    def __init__(self, bpy, commands):
        self.bpy = bpy
        self.commands = commands
        self.workspace = commands.workspace

    def _stem(self, folder, name):
        if not isinstance(name, str) or not STEM.fullmatch(name):
            raise CommandError("InvalidArgument", "The name of the pictures has letters, digits, - and _ only")
        # The path of a picture goes through every check; the folder alone has no extension to check.
        self.workspace.path(f"{folder}.png", ".png")
        return f"{folder}/{name}_"

    def animation(self, folder, frame_start, frame_end, step=1, name="frame", transparent=None, seconds=280.0):
        """Generator; see jobs.py. One step for each picture. Ends early, with the next frame to
        render, when another picture would not fit in the time of the command."""
        frames = frame_range(frame_start, frame_end, step, MAX_PICTURES)
        if frame_start < 0:
            raise SemanticError("InvalidArgument", "Pictures are numbered from 0; move the movement to later frames")
        stem = self._stem(folder, name)
        scene = self.bpy.context.scene
        if scene.camera is None:
            raise CommandError("Conflict", "The scene has no camera")
        until = time.monotonic() + seconds - REPLY_SECONDS
        place = self.workspace.root.joinpath(folder)
        made = not os.path.lexists(place)
        if made:
            place.mkdir()
        settings = scene.render.image_settings
        previous = (scene.render.film_transparent, settings.color_mode)
        rendered, slowest, following = 0, 0.0, None
        started = time.monotonic()
        try:
            if transparent is not None:
                scene.render.film_transparent = transparent
                settings.color_mode = "RGBA" if transparent else "RGB"
            # Every name is looked at before the first picture, so that an old file is found at once.
            for frame in frames:
                target = self.workspace.path(f"{stem}{frame:06d}.png", ".png")
                if os.path.lexists(target) and not self.commands.rendered_here(target):
                    raise FileRefusal("exists")
            with Playing(self.bpy) as playing:
                for frame in frames:
                    begun = time.monotonic()
                    if rendered and begun + slowest * 1.25 > until:
                        following = frame
                        break
                    playing.at(frame)
                    self.commands.render({"path": f"{stem}{frame:06d}.png"})
                    rendered += 1
                    slowest = max(slowest, time.monotonic() - begun)
                    yield rendered, len(frames)
        finally:
            scene.render.film_transparent, settings.color_mode = previous
            if made and not rendered:
                with contextlib.suppress(OSError):
                    place.rmdir()
        last = frames[rendered - 1]
        return {
            "folder": folder, "pattern": f"{name}_######.png", "frame_start": frame_start, "frame_end": last,
            "step": step, "pictures": rendered, "complete": following is None, "next_frame": following,
            "seconds_per_picture": round((time.monotonic() - started) / rendered, 3),
            "width": int(scene.render.resolution_x * scene.render.resolution_percentage / 100),
            "height": int(scene.render.resolution_y * scene.render.resolution_percentage / 100),
            "format": "png", "changed": True,
        }

    @staticmethod
    def _size(path):
        """The size in pixels of a PNG."""
        with open(path, "rb") as stream:
            header = stream.read(24)
        if header[:8] != b"\x89PNG\r\n\x1a\n" or header[12:16] != b"IHDR":
            raise CommandError("InvalidArgument", "A picture of the sequence is not a PNG")
        return struct.unpack(">II", header[16:24])

    def video(self, folder, path, frame_start, frame_end, fps, step=1, name="frame", quality="HIGH", audio=None):
        bpy = self.bpy
        suffix = os.path.splitext(path)[1].lower() if isinstance(path, str) else ""
        if suffix not in CONTAINERS:
            raise CommandError("InvalidArgument", "A video is an .mp4 or a .webm")
        if not bpy.app.ffmpeg.supported:
            raise CommandError("Unsupported", "This Blender was made without video")
        if not _finite(fps) or not 1 <= float(fps) <= 240 or quality not in QUALITIES:
            raise CommandError("InvalidArgument", "The speed or the quality of the video is not valid")
        frames = frame_range(frame_start, frame_end, step, MAX_PICTURES)
        target = self.workspace.output(path, suffix)
        if os.path.lexists(target):
            raise FileRefusal("exists")
        stem = self._stem(folder, name)
        pictures = [self.workspace.path(f"{stem}{frame:06d}.png", ".png", existing=True) for frame in frames]
        size = self._size(pictures[0])
        if not all(2 <= side <= 8192 for side in size):
            raise CommandError("InvalidArgument", "The pictures are too small or too large for a video")
        if size[0] % 2 or size[1] % 2:
            raise CommandError("InvalidArgument", "A video needs pictures with an even width and height")
        if any(self._size(picture) != size for picture in pictures):
            raise CommandError("InvalidArgument", "The pictures do not all have the same size")
        sound = None
        if audio is not None:
            kind = os.path.splitext(audio)[1].lower() if isinstance(audio, str) else ""
            if kind not in {".wav", ".flac", ".ogg", ".mp3"}:
                raise CommandError("InvalidArgument", "The sound is a .wav, .flac, .ogg or .mp3")
            sound = self.workspace.path(audio, kind, existing=True)
        temporary = os.path.join(os.path.dirname(target), f".semwright-video-{secrets.token_hex(8)}{suffix}")
        sounds = set(bpy.data.sounds)
        # A scene of its own: nothing of the open one is touched.
        scene = bpy.data.scenes.new(".semwright-video")
        try:
            self._prepare(scene, pictures, size, float(fps), suffix, quality, sound)
            scene.render.filepath = temporary
            if "FINISHED" not in bpy.ops.render.render(animation=True, scene=scene.name):
                raise CommandError("BackendFailed", "The video was not finished")
            meta = os.lstat(temporary)
            if not stat.S_ISREG(meta.st_mode) or not 0 < meta.st_size <= MAX_VIDEO_BYTES:
                raise CommandError("BackendFailed", "The video is empty or too large")
            os.chmod(temporary, 0o600)
            digest, length = file_digest(temporary)
            try:
                publish_new(temporary, target)
            except FileExistsError as error:
                raise FileRefusal("exists") from error
        finally:
            bpy.data.scenes.remove(scene)
            for item in set(bpy.data.sounds) - sounds:
                bpy.data.sounds.remove(item)
            with contextlib.suppress(FileNotFoundError):
                os.unlink(temporary)
        return {
            "path": path, "format": suffix[1:], "bytes": length, "sha256": digest, "pictures": len(frames),
            "fps": float(fps), "seconds": round(len(frames) / float(fps), 3), "width": size[0], "height": size[1],
            "audio": sound is not None, "changed": True,
        }

    @staticmethod
    def _prepare(scene, pictures, size, fps, suffix, quality, sound):
        render = scene.render
        render.resolution_x, render.resolution_y = size
        render.resolution_percentage = 100
        render.fps = max(1, round(fps))
        render.fps_base = render.fps / fps
        render.use_sequencer, render.use_compositing = True, False
        scene.frame_start, scene.frame_end = 1, len(pictures)
        # The pictures already have their final colours.
        scene.view_settings.view_transform = "Standard"
        scene.view_settings.look = "None"
        scene.view_settings.exposure, scene.view_settings.gamma = 0.0, 1.0
        editor = scene.sequence_editor_create()
        strips = getattr(editor, "strips", None)
        if strips is None:
            strips = editor.sequences
        strip = strips.new_image("pictures", pictures[0], channel=1, frame_start=1)
        for picture in pictures[1:]:
            strip.elements.append(os.path.basename(picture))
        # Blender counts only the first picture of a strip until it is told how many there are.
        strip.frame_final_duration = len(pictures)
        if sound is not None:
            heard = strips.new_sound("sound", sound, channel=2, frame_start=1)
            if heard.frame_final_duration > len(pictures):
                heard.frame_final_duration = len(pictures)
        settings = render.image_settings
        if hasattr(settings, "media_type"):
            settings.media_type = "VIDEO"
        settings.file_format = "FFMPEG"
        settings.color_mode = "RGB"
        container, codec, audio_codec = CONTAINERS[suffix]
        video = render.ffmpeg
        video.format, video.codec = container, codec
        video.constant_rate_factor = QUALITIES[quality]
        video.audio_codec = audio_codec if sound is not None else "NONE"
        video.audio_bitrate = 192
