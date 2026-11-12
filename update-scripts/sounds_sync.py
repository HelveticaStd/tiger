#!/usr/bin/env python3
"""Compare the sound events in the game's Master Bank.strings.bank with src/vic3/tables/sounds.rs.

Usage: sounds_sync.py [--apply] [--bank PATH]

With --apply, adds and removes entries in sounds.rs (keeping its case-insensitive order).
Remember to bump the LAST UPDATED header yourself.
"""
import argparse
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from stdt import decode  # noqa: E402

REPO = Path(__file__).resolve().parent.parent
TABLE = REPO / "src/vic3/tables/sounds.rs"
GAME = Path(os.environ.get("VIC3_GAME", "~/.local/share/Steam/steamapps/common/Victoria 3")).expanduser()
ENTRY = re.compile(r'^    "((?:event|snapshot):/[^"]*)",$')


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--apply", action="store_true")
    ap.add_argument("--bank", default=GAME / "game/sound/banks/Master Bank.strings.bank", type=Path)
    a = ap.parse_args()

    bank = {s for s in decode(a.bank) if s.startswith(("event:/", "snapshot:/"))}
    lines = TABLE.read_text().split("\n")
    table = {m.group(1) for line in lines if (m := ENTRY.match(line))}
    bank_lc = {s.lower() for s in bank}
    table_lc = {s.lower() for s in table}
    added = sorted(s for s in bank if s.lower() not in table_lc)
    gone = sorted(s for s in table if s.lower() not in bank_lc)

    print(f"bank {len(bank)}, table {len(table)}")
    for s in added:
        print(f"  + {s}")
    for s in gone:
        print(f"  - {s}")
    if not a.apply or not (added or gone):
        return

    gone_set = set(gone)
    lines = [line for line in lines if not ((m := ENTRY.match(line)) and m.group(1) in gone_set)]
    for s in added:
        entries = [(i, m.group(1)) for i, line in enumerate(lines) if (m := ENTRY.match(line))]
        pos = next((i for i, n in entries if n.lower() > s.lower()), entries[-1][0] + 1)
        lines.insert(pos, f'    "{s}",')
    TABLE.write_text("\n".join(lines))
    print(f"updated {TABLE.relative_to(REPO)}")


if __name__ == "__main__":
    main()
