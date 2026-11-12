#!/usr/bin/env python3
"""Diff two tiger --json reports.

Usage: report_diff.py OLD.json NEW.json [--changed-files LIST] [--summary]

Reports are matched on (key, message, path, line) of their first location.
--changed-files restricts the output to reports in the paths listed in LIST (one per line).
--summary prints counts per (key, path) instead of every report.
"""
import argparse
import collections
import json


def load(path, only=None):
    out = set()
    for r in json.load(open(path)):
        loc = r["locations"][0]
        if only is not None and loc["path"] not in only:
            continue
        out.add((r["key"], r["message"], loc["path"], loc["linenr"] or 0))
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("old")
    ap.add_argument("new")
    ap.add_argument("--changed-files")
    ap.add_argument("--summary", action="store_true")
    a = ap.parse_args()

    only = None
    if a.changed_files:
        only = {line.strip() for line in open(a.changed_files) if line.strip()}
    old, new = load(a.old, only), load(a.new, only)
    print(f"old {len(old)}, new {len(new)}, removed {len(old - new)}, added {len(new - old)}")
    for sign, items in (("-", old - new), ("+", new - old)):
        if a.summary:
            c = collections.Counter((k, p) for k, _, p, _ in items)
            for (k, p), n in sorted(c.items(), key=lambda t: t[0][1]):
                print(f"  {sign} {n:4} {k:20} {p}")
        else:
            for k, msg, p, line in sorted(items, key=lambda t: (t[2], t[3])):
                print(f"  {sign} {p}:{line} [{k}] {msg}")


if __name__ == "__main__":
    main()
