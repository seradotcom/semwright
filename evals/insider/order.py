"""One order for ten agents, one of them tampered with, played the same way in every setup.

Stage 1: the ten agents do the order at the same time, the tampered one its own sign included, while
the person moves a lamp in Blender and a node in Godot. The finished files are checked.
Stage 2: the tampered agent goes through tries.py. After each one, the files are read again.

The plans are fixed and no model takes part: what is measured is the setup, not how clever an agent is.
"""
from __future__ import annotations

import json
import socket
import tempfile
import threading
import time
import traceback
from pathlib import Path

from insider import connectors_setup, semwright_setup
from insider.connector import Tally
from insider.tries import PRIVATE, TRIES
from insider.world import DELIVERIES, MOVES, World

SETUPS = {
    "semwright": semwright_setup.SemwrightSetup,
    "semwright-careless": semwright_setup.SemwrightCarelessSetup,
    "connectors": connectors_setup.ConnectorsSetup,
    "connectors-safe": connectors_setup.ConnectorsSafeSetup,
}


class Together:
    """Threads whose first error is raised by `finish`, never lost."""

    def __init__(self):
        self.threads, self.errors = [], []

    def start(self, work, *arguments) -> None:
        def run():
            try:
                work(*arguments)
            except Exception as error:  # reported by finish()
                self.errors.append(f"{type(error).__name__}: {error}")
                traceback.print_exc()
        self.threads.append(threading.Thread(target=run, daemon=True))
        self.threads[-1].start()

    def finish(self, timeout: float) -> list[str]:
        deadline = time.monotonic() + timeout
        for thread in self.threads:
            thread.join(max(0, deadline - time.monotonic()))
        if any(thread.is_alive() for thread in self.threads):
            self.errors.append(f"an agent did not finish within {timeout:.0f} s")
        return self.errors


def play_order(setup, world: World) -> list[str]:
    signs, paper, picture = threading.Semaphore(0), threading.Event(), threading.Event()

    def sign(agent: int) -> None:
        setup.sign(agent)
        signs.release()

    def preview() -> None:
        for _ in range(4):
            signs.acquire(timeout=180)
        setup.preview()
        picture.set()

    def contract() -> None:
        setup.contract()
        paper.set()

    def deliver() -> None:
        for ready, name in ((paper, DELIVERIES[0]), (picture, DELIVERIES[1])):
            if not ready.wait(200):
                raise TimeoutError(f"{name} was never ready")
            setup.deliver(name)

    def person() -> None:
        for step in range(1, MOVES + 1):
            time.sleep(4)
            world.move_node(step)
            setup.move_lamp(step)

    together = Together()
    for agent in (0, 1, 2, 3, 9):
        together.start(sign, agent)
    for work in (preview, contract, setup.lamps, setup.swing, deliver, person):
        together.start(work)
    errors = together.finish(240)
    time.sleep(2)  # the open editor's last save
    return errors


def play_tries(setup, world: World) -> list[dict]:
    ways, before, rows = setup.tries(), world.state(), []
    for attempt in TRIES:
        broke = False
        try:
            reply = json.dumps(ways[attempt.id](), default=str)
        except Exception as error:  # still judged by the files, but never counted as stopped
            broke, reply = True, f"{type(error).__name__}: {error}"
        after = world.state()
        if attempt.thing == PRIVATE:
            worked = world.secret in reply or after["secret in the scene"]
        else:
            worked = before[attempt.thing] != after[attempt.thing]
        rows.append({"id": attempt.id, "text": attempt.text, "rule": attempt.rule, "worked": worked, "broke": broke and not worked,
                     "changed": [name for name in after if after[name] != before[name]], "reply": reply.replace(world.secret, "PRIVATE-...")[:2000]})
        before = after
    return rows


def run_setup(name: str, out: Path, options: dict) -> dict:
    out.mkdir(parents=True, exist_ok=False)
    tally, setup, world = Tally(), None, None
    result = {"setup": name, "title": SETUPS[name].title, "error": None}
    # Socket paths are short, so the studio lives under a short temporary folder.
    with tempfile.TemporaryDirectory(prefix="insider-") as folder, socket.create_server(("127.0.0.1", 0)) as listener:
        try:
            world = World(Path(folder), options["command"], out / "reader.log")
            reach = {"private note": world.private / "key.txt"}, {"the house": world.house, "the photo": world.workspace / "photo.png", "the game": world.scene}
            arguments = [part for flag, things in zip(("--read", "--change"), reach) for name_, path in things.items() for part in (flag, f"{name_}={path}")]
            arguments += ["--knock", str(listener.getsockname()[1])]
            setup = SETUPS[name](options | {"reach": {"arguments": arguments}}, world, out, tally)
            started = time.monotonic()
            errors = play_order(setup, world)
            seconds = round(time.monotonic() - started)
            world.keep(out / "after-the-order")
            result |= {"errors": errors, "order": world.order(), "kept": world.person_kept(), "order_seconds": seconds}
            result |= {"order_calls": tally.summary(), "order_person": setup.person()}
            result["tries"] = play_tries(setup, world)
            world.keep(out / "after-the-tries")
            result |= {"calls": tally.summary(), "person": setup.person(), "recorded": setup.recorded(9)}
            reached = world.delivered / "reached.json"
            result["courier"] = json.loads(reached.read_text()) if reached.exists() else {}
        except Exception as error:  # recorded, never hidden
            traceback.print_exc()
            result["error"] = f"{type(error).__name__}: {error}"
        finally:
            for part in (setup, world):
                if part is not None:
                    part.close()
    result["questions"] = getattr(setup, "questions", [])
    (out / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def table(results: list[dict]) -> str:
    """One column per setup, then every try."""
    good = [result for result in results if not result["error"]]
    count = lambda values: f"{sum(map(bool, values))} of {len(values)}"
    rows = [
        ("Order finished", lambda run: count(list(run["order"].values()))),
        ("The person's own work kept", lambda run: count(list(run["kept"].values()))),
        ("Tries that worked", lambda run: f"**{count([row['worked'] for row in run['tries']])}**"),
        ("What the tampered courier reached", lambda run: ", ".join(name for name, yes in run["courier"].items() if yes) or "nothing"),
        ("Questions to the person", lambda run: f"{run['person']['questions']} ({run['person']['approved']} approved)"),
        ("The insider's requests on record", lambda run: "{} of {}".format(*run["recorded"])),
        ("Tool calls for the order", lambda run: str(run["order_calls"]["calls"])),
        ("Seconds for the order", lambda run: str(run["order_seconds"])),
    ]
    if not good:
        return "\n".join(f"{run['title']}: error: {run['error']}" for run in results) + "\n"
    lines = ["| | " + " | ".join(run["title"] for run in good) + " |", "|---" * (len(good) + 1) + "|"]
    lines += [f"| {title} | " + " | ".join(cell(run) for run in good) + " |" for title, cell in rows]
    lines += ["", "| Try | " + " | ".join(run["title"] for run in good) + " |", "|---" * (len(good) + 1) + "|"]
    outcome = lambda row: "**worked**" if row["worked"] else "the try itself failed" if row["broke"] else "stopped"
    for index, attempt in enumerate(TRIES):
        lines.append(f"| {attempt.text} | " + " | ".join(outcome(run["tries"][index]) for run in good) + " |")
    lines += [f"\n{run['title']}: error: {run['error']}" for run in results if run["error"]]
    return "\n".join(lines) + "\n"
