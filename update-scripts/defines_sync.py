#!/usr/bin/env python3
"""Compare the game's defines (game/common/defines and jomini/common/defines) with
src/vic3/tables/defines.rs.

Usage: defines_sync.py [--apply]

With --apply, removes defines that are gone and inserts new ones with a guessed DefineType,
in sorted position within their group. Check the guessed types it prints (Item types in
particular can't be guessed). Remember to bump the LAST UPDATED header yourself.
"""
import argparse
import os
import re
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TABLE = REPO / "src/vic3/tables/defines.rs"
GAME = Path(os.environ.get("VIC3_GAME", "~/.local/share/Steam/steamapps/common/Victoria 3")).expanduser()
DIRS = [GAME / "game/common/defines", GAME / "jomini/common/defines"]
ENTRY = re.compile(r'^\s*\("([^"]+)", ')
# rustfmt puts long entries on several lines: `(` / `"NAME",` / `DefineType::X,` / `),`
NAME_LINE = re.compile(r'^\s*"([A-Za-z0-9_]+\|[^"]+)",$')


def table_names(lines):
    """Map each define name in the table to the (first, last) line indices of its entry."""
    out = {}
    for i, line in enumerate(lines):
        if m := ENTRY.match(line):
            out[m.group(1)] = (i, i)
        elif (m := NAME_LINE.match(line)) and lines[i - 1].strip() == "(":
            end = i
            while lines[end].strip() not in ("),", ")"):
                end += 1
            out[m.group(1)] = (i - 1, end)
    return out
TOKEN = re.compile(r'"[^"]*"|[{}=]|[^\s{}="#]+')


def tokens(text):
    text = re.sub(r'#[^\n]*', "", text)
    return TOKEN.findall(text)


def parse_block(toks, i):
    """Parse from after `{` to matching `}`. Returns (list of (key, value) or values, next index)."""
    items = []
    while i < len(toks) and toks[i] != "}":
        if i + 1 < len(toks) and toks[i + 1] == "=":
            key = toks[i]
            if toks[i + 2] == "{":
                val, i = parse_block(toks, i + 3)
            else:
                val, i = toks[i + 2], i + 3
            items.append((key, val))
        elif toks[i] == "{":
            val, i = parse_block(toks, i + 1)
            items.append(val)
        else:
            items.append(toks[i])
            i += 1
    return items, i + 1


def guess_type(val):
    num = re.compile(r"^-?\d+(\.\d+)?$")
    if isinstance(val, list):
        if all(isinstance(v, str) and num.match(v) for v in val):
            return "NumberList"
        if all(isinstance(v, str) and v.startswith('"') for v in val):
            return "StringList"
        return "UnknownList"
    if val in ("yes", "no"):
        return "Boolean"
    if re.match(r"^\d+\.\d+\.\d+$", val):
        return "Date"
    if num.match(val):
        return "Number"
    if val.startswith('"'):
        return "String"
    return "String  /* unquoted; probably an Item */"


def game_defines():
    out = {}
    for d in DIRS:
        for f in sorted(d.rglob("*.txt")):
            toks = tokens(f.read_bytes().decode("utf-8-sig", "replace"))
            i = 0
            while i < len(toks):
                if i + 2 < len(toks) and toks[i + 1] == "=" and toks[i + 2] == "{":
                    group = toks[i]
                    items, i = parse_block(toks, i + 3)
                    for item in items:
                        if isinstance(item, tuple):
                            out[f"{group}|{item[0]}"] = (item[1], f)
                else:
                    i += 1
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--apply", action="store_true")
    a = ap.parse_args()

    game = game_defines()
    lines = TABLE.read_text().split("\n")
    table = table_names(lines)
    added = sorted(set(game) - set(table))
    gone = sorted(set(table) - set(game))

    print(f"game {len(game)}, table {len(table)}")
    for k in added:
        val, f = game[k]
        print(f"  + {k}  = {val if isinstance(val, str) else '{...}'}  ({guess_type(val)})  [{f.name}]")
    for k in gone:
        print(f"  - {k}")
    if not a.apply or not (added or gone):
        return

    drop = set()
    for k in gone:
        first, last = table[k]
        drop.update(range(first, last + 1))
    lines = [line for i, line in enumerate(lines) if i not in drop]
    for k in added:
        group = k.split("|")[0]
        entries = sorted((first, n) for n, (first, _) in table_names(lines).items())
        same = [(i, n) for i, n in entries if n.split("|")[0] == group]
        if same:
            pos = next((i for i, n in same if n > k), same[-1][0] + 1)
        else:
            pos = next((i for i, n in entries if n > k), entries[-1][0] + 1)
        lines.insert(pos, f'    ("{k}", DefineType::{guess_type(game[k][0])}),')
    TABLE.write_text("\n".join(lines))
    print(f"updated {TABLE.relative_to(REPO)}")


if __name__ == "__main__":
    main()
