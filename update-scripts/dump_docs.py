#!/usr/bin/env python3
"""Regenerate the script docs and GUI datatype dumps with a headless, unmodded Victoria 3.

Usage: dump_docs.py [--timeout SECONDS]

Runs the `script_docs` and `dump_data_types` console commands, and copies the results to docs/ and
logs/data_types/ in the Paradox user directory (VIC3_USER). The previous files are kept in
update-scripts/out/previous/. Do not run this at the same time as game_test.py.
"""

import argparse
import os
import shutil
import sys
from pathlib import Path

from game_test import RUN, Game

USER = Path(
    os.environ.get("VIC3_USER", Path.home() / ".local/share/Paradox Interactive/Victoria 3")
)
PREVIOUS = Path(__file__).resolve().parent / "out/previous"
DUMPS = {"script_docs": "docs", "dump_data_types": "logs/data_types"}


def sizes(folder):
    return {p.name: p.stat().st_size for p in folder.glob("*")}


def dump(game, command, folder):
    """Run a console command and wait until the files it writes stop growing."""
    reply = game.request("console", command)
    print(f"{command}: {reply}")
    if not reply.startswith("ok\t1"):
        sys.exit(f"{command} failed")
    last = {}

    def settled():
        nonlocal last
        before, last = last, sizes(folder)
        return last and all(last.values()) and last == before

    game.wait_for(f"the output of {command}", settled)


def publish(folder):
    """Copy a dumped folder to the user directory, after saving the files it replaces."""
    target, saved = USER / folder, PREVIOUS / folder
    if target.exists():
        shutil.rmtree(saved, ignore_errors=True)
        shutil.copytree(target, saved)
    shutil.copytree(RUN / folder, target, dirs_exist_ok=True)
    for name, size in sorted(sizes(RUN / folder).items()):
        print(f"  {target / name}  {size}")


def main():
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--timeout", type=int, default=300)
    args = ap.parse_args()

    shutil.rmtree(RUN, ignore_errors=True)
    RUN.mkdir(parents=True)
    (RUN / "content_load.json").write_text('{"disabledDLC":[],"enabledMods":[]}')
    game = Game(args.timeout)
    try:
        game.start("BEL")
        for command, folder in DUMPS.items():
            dump(game, command, RUN / folder)
    finally:
        game.stop()
    for folder in DUMPS.values():
        publish(folder)


if __name__ == "__main__":
    main()
