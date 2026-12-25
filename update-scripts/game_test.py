#!/usr/bin/env python3
"""Run script in a headless Victoria 3 and show the errors the game logs for it.

Usage: game_test.py MOD_DIR [GUI...] [--tag BEL] [--days N] [--eval TEXT]... [--timeout SECONDS]

MOD_DIR has the layout of a mod, without needing metadata. Every key in its
common/scripted_guis/*.txt is a test, executed in order with the player country as root, or only
the ones named as GUI. See game_testing.md for how to write tests and read the results.

The game runs from a copy of the mod in ~/.cache/tiger-game-test with its own user directory.
"""

import argparse
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

GAME = Path(
    os.environ.get("VIC3_GAME", Path.home() / ".local/share/Steam/steamapps/common/Victoria 3")
)
HARNESS = Path(os.environ.get("VIC3_HARNESS", Path.home() / "Projects/vic3-harness"))
# Not under /tmp: steam-run gives the game a private /tmp.
RUN = Path.home() / ".cache/tiger-game-test"
MONTHS = "January February March April May June July August September October November December"
MONTH_DAYS = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334]
ROOT = "GuiScope.SetRoot(GetPlayer.MakeScope).End"


def test_names(mod):
    names = []
    for path in sorted((mod / "common/scripted_guis").glob("*.txt")):
        names += re.findall(r"^(\w+)\s*=\s*\{", path.read_text("utf-8-sig"), re.M)
    return names


def marker(name, text):
    log = f'error_log = "{text}" debug_log = "{text}"'
    return f"{name} = {{ scope = country effect = {{ {log} }} }}\n"


def install(source, names):
    """Copy the mod, and add scripted GUIs that write markers around each test to the logs."""
    shutil.rmtree(RUN, ignore_errors=True)
    mod = RUN / "mod/test"
    shutil.copytree(source, mod)
    for path in [*mod.rglob("*.txt"), *mod.rglob("*.yml")]:
        path.write_text(path.read_text("utf-8-sig"), "utf-8-sig")
    (mod / ".metadata").mkdir(exist_ok=True)
    (mod / ".metadata/metadata.json").write_text(
        '{"name":"test","id":"","version":"1","supported_game_version":"*.*.*",'
        '"short_description":"","tags":[],"relationships":[],"game_custom_data":{}}'
    )
    markers = "".join(marker(f"tiger_begin_{n}", f"TIGER {n}") for n in [*names, "later"])
    # The logs are written in blocks, so padding is needed to get the last lines out.
    padding = 'error_log = "TIGERPAD" debug_log = "TIGERPAD" ' * 150
    markers += f"tiger_flush = {{ scope = country effect = {{ {padding} }} }}\n"
    (mod / "common/scripted_guis/zz_tiger_markers.txt").write_text(markers, "utf-8-sig")
    (RUN / "content_load.json").write_text(
        f'{{"disabledDLC":[],"enabledMods":[{{"path":"{mod}"}}]}}'
    )


class Game:
    def __init__(self, timeout):
        self.timeout = timeout
        shim = RUN / "v3shim.so"
        source = HARNESS / "shim/v3shim.c"
        subprocess.run(
            ["cc", "-O2", "-shared", "-fPIC", "-o", shim, source, "-ldl"], check=True
        )
        env = {k: v for k, v in os.environ.items() if k not in ("DISPLAY", "WAYLAND_DISPLAY")}
        env |= {"SDL_VIDEODRIVER": "offscreen", "SDL_AUDIODRIVER": "dummy"}
        env["V3SHIM_SOCKET"] = str(RUN / "v3.sock")
        args = ["steam-run", "env", f"LD_PRELOAD={shim}", "./victoria3", "-gdpr-compliant"]
        args += ["-nographics", "-nosounds", "-debug_mode", f"-userdir={RUN}"]
        with open(RUN / "game.out", "w") as out:
            self.process = subprocess.Popen(
                args, cwd=GAME / "binaries", env=env, stdout=out, stderr=out, start_new_session=True
            )
        self.connection = None

    def wait_for(self, what, ready):
        for _ in range(self.timeout):
            if self.process.poll() is not None:
                sys.exit(f"the game ended while waiting for {what}{crash_report()}")
            if ready():
                return
            time.sleep(1)
        sys.exit(f"timed out waiting for {what}")

    def start(self, tag):
        path = RUN / "v3.sock"
        self.wait_for("the main menu", path.exists)
        self.connection = socket.socket(socket.AF_UNIX)
        self.connection.settimeout(60)
        self.connection.connect(str(path))
        self.replies = self.connection.makefile(encoding="utf-8", errors="replace")
        self.request("start", tag)
        self.wait_for("the new game", lambda: self.eval("[GetPlayer.GetNameNoFormatting]"))

    def request(self, *words):
        try:
            self.connection.sendall(("\t".join(words) + "\n").encode())
            reply = self.replies.readline().rstrip("\n")
        except OSError as e:
            reply = ""
            print(f"no reply to {words}: {e}")
        if not reply:
            sys.exit(f"the game stopped answering{crash_report()}")
        return reply

    def eval(self, text):
        reply = self.request("eval", text)
        return reply[3:] if reply.startswith("ok\t") else ""

    def execute(self, gui):
        reply = self.request("exec", f"GetScriptedGui('{gui}').Execute({ROOT})")
        if reply != "ok":
            print(f"{gui}: {reply}")

    def today(self):
        month, day, year = self.eval("[TimeKeeper.GetCurrentDate.GetString]").replace(
            ",", ""
        ).split()
        return int(year) * 365 + MONTH_DAYS[MONTHS.split().index(month)] + int(day)

    def advance(self, days):
        until = self.today() + days
        self.request("exec", "TimeKeeper.TogglePause")
        self.wait_for("the days to pass", lambda: self.today() >= until)
        self.request("exec", "TimeKeeper.TogglePause")

    def stop(self):
        try:
            os.killpg(self.process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.process.wait()
        # steam-run starts the game in a session of its own
        subprocess.run(["pkill", "-9", "-f", f"^./victoria3 .*-userdir={RUN}$"])


def crash_report():
    reports = sorted((RUN / "crashes").glob("*/exception.txt"))
    text = reports[-1].read_text(errors="replace")[:600] if reports else ""
    return f"\n{text}\nSee {RUN}/logs/error.log for what was being loaded."


def log_lines(name):
    """The lines of a log including its rotated parts, oldest first."""
    logs = RUN / "logs"
    rotated = sorted(
        logs.glob(f"{name}.*.log"), key=lambda p: int(p.name.split(".")[1]), reverse=True
    )
    text = "".join(p.read_text(errors="replace") for p in [*rotated, logs / f"{name}.log"])
    return text.splitlines()


def sections(name):
    """Split a log into the text before the first test, and the lines of each test."""
    result = {"": []}
    current = result[""]
    for line in log_lines(name):
        if "TIGERPAD" in line:
            continue
        if m := re.search(r": TIGER (\w+)$", line):
            current = result.setdefault(m[1], [])
        elif line.strip() and "Script system error!" not in line:
            current.append(re.sub(r"^\[[\d:]+\]\[[^\]]*\]: ", "", line).strip())
    return result


def show(title, lines):
    print(title)
    counts = {}
    for line in lines:
        counts[line] = counts.get(line, 0) + 1
    for line, count in counts.items():
        print(f"    {line}" + (f"  (x{count})" if count > 1 else ""))


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("mod", type=Path)
    parser.add_argument("gui", nargs="*")
    parser.add_argument("--tag", default="BEL", help="country to play")
    parser.add_argument("--days", type=int, default=0, help="days to advance after the tests")
    parser.add_argument(
        "--eval", action="append", default=[], help="localization text to evaluate at the end"
    )
    parser.add_argument("--timeout", type=int, default=180, help="seconds to wait for the game")
    args = parser.parse_args()

    names = args.gui or test_names(args.mod)
    install(args.mod, names)
    ours = [str(p.relative_to(args.mod)) for p in args.mod.rglob("*") if p.is_file()]
    game = Game(args.timeout)
    try:
        game.start(args.tag)
        for name in names:
            game.execute(f"tiger_begin_{name}")
            game.execute(name)
        game.execute("tiger_begin_later")
        if args.days:
            game.advance(args.days)
        values = [(text, game.eval(text)) for text in args.eval]
        game.execute("tiger_flush")
        time.sleep(3)
    finally:
        game.stop()

    errors, debug = sections("error"), sections("debug")
    loading = errors[""]
    load_errors = [
        f"{loading[i - 1]} | {line}" if line.startswith("Script location") and i else line
        for i, line in enumerate(loading)
        if any(path in line for path in ours)
    ]
    if load_errors:
        show("while loading:", load_errors)
    for name in [*names, "later"]:
        found = errors.get(name, [])
        if name == "later":
            # The rest of the game is running too, so show only what mentions the mod's files.
            found = [
                f"{found[i - 1]} | {line}"
                for i, line in enumerate(found)
                if i and any(path in line for path in ours)
            ]
        logged = [line for line in debug.get(name, []) if any(path in line for path in ours)]
        if name != "later" or found or logged:
            show(f"{name}: {'ERROR' if found else 'clean'}", [*found, *(f"log {x}" for x in logged)])
    for text, value in values:
        print(f"eval {text}\n    {value}")


if __name__ == "__main__":
    main()
