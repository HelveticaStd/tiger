#!/usr/bin/env python3
"""Compare the vic3 script docs (docs/*.log) with tiger's tables.

Usage: docs_compare.py [--section NAME ...] [--all-scopes]

Sections: triggers, effects, iterators, targets, on_actions, modifiers.
"""
import argparse
import os
import re
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TABLES = REPO / "src/vic3/tables"
USER = Path(os.environ.get("VIC3_USER", "~/.local/share/Paradox Interactive/Victoria 3")).expanduser()
DOCS = USER / "docs"

CONTROL = {
    "and", "or", "not", "nor", "nand", "all_false", "any_false", "always", "if", "else",
    "else_if", "while", "switch", "custom_tooltip", "custom_description", "hidden_effect",
    "hidden_trigger", "calc_true_if", "trigger_if", "trigger_else", "trigger_else_if",
    "random_list", "random_log_scopes",
}
GEO_ITER = re.compile(r"^(country|province|state|state_region|strategic_region)_in_")
ITER = re.compile(r"^(any|every|random|ordered)_(.*)$")


def read(path):
    # The docs may contain invalid UTF-8
    return Path(path).read_bytes().decode("utf-8", "replace")


def camel(s):
    s = s.strip()
    if s in ("none", ""):
        return "None"
    return "".join(p.capitalize() for p in s.split("_"))


def scope_set(text):
    return {camel(x) for x in text.split(",") if x.strip()}


def parse_md(path):
    """triggers.log / effects.log: `## name` ... `**Supported Scopes**: a, b`"""
    out, cur = {}, None
    for line in read(path).splitlines():
        if m := re.match(r"^## (\S+)", line):
            cur = m.group(1)
            out[cur] = {"scopes": set(), "targets": set()}
        elif cur is None:
            continue
        elif m := re.match(r"^\*\*Supported Scopes\*\*: (.*)$", line):
            out[cur]["scopes"] = scope_set(m.group(1))
        elif m := re.match(r"^\*\*Supported Targets\*\*: (.*)$", line):
            out[cur]["targets"] = scope_set(m.group(1))
    return out


def parse_targets(path):
    out, cur = {}, None
    for line in read(path).splitlines():
        if m := re.match(r"^### (\S+)", line):
            cur = m.group(1)
            out[cur] = {"scopes": set(), "targets": set()}
        elif cur is None:
            continue
        elif m := re.match(r"^Input Scopes: ?(.*)$", line):
            out[cur]["scopes"] = scope_set(m.group(1))
        elif m := re.match(r"^Output Scopes: ?(.*)$", line):
            out[cur]["targets"] = scope_set(m.group(1))
    return out


def split_top(s):
    parts, depth, cur = [], 0, ""
    for ch in s:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append(cur.strip())
            cur = ""
        else:
            cur += ch
    if cur.strip():
        parts.append(cur.strip())
    return parts


def tuples(text):
    """Yield the contents of every (...) tuple that starts a line."""
    text = re.sub(r"//[^\n]*", "", text)
    i = 0
    for m in re.finditer(r"(?m)^\s*\(", text):
        if m.start() < i:
            continue
        j, depth = m.end() - 1, 0
        while True:
            ch = text[j]
            if ch == "(":
                depth += 1
            elif ch == ")":
                depth -= 1
                if depth == 0:
                    break
            elif ch == '"':
                j = text.index('"', j + 1)
            j += 1
        i = j
        yield text[m.end():j]


def scopes_of(expr):
    if "all_but_none" in expr or "Scopes::all()" in expr:
        return {"ALL"}
    return set(re.findall(r"Scopes::([A-Za-z]+)", expr))


def parse_table(path):
    """Returns (entries, arg_entries). Entries are 3-tuples (Scopes, "name", x),
    arg_entries are 4-tuples (Scopes, "name", Scopes, ArgumentValue)."""
    out, args = {}, {}
    for t in tuples(read(path)):
        parts = split_top(t)
        if len(parts) < 3 or not parts[0].startswith("Scopes") or not parts[1].startswith('"'):
            continue
        name = parts[1].strip('"')
        rest = " ".join(", ".join(parts[2:]).split())
        entry = {"scopes": scopes_of(parts[0]), "targets": scopes_of(parts[2]), "rest": rest}
        (args if len(parts) == 4 else out).setdefault(name, []).append(entry)
    return out, args


def removed(entries):
    return all(e["rest"].startswith("Removed(") for e in entries)


def compare(label, doc, tbl, check_targets=False, all_scopes=False, known=()):
    print(f"===== {label}")
    for n in sorted(set(doc) - set(tbl) - set(known)):
        d = doc[n]
        print(f"  NEW   {n}  scopes={sorted(d['scopes'])} targets={sorted(d['targets'])}")
    for n in sorted(set(tbl) - set(doc)):
        if removed(tbl[n]) or n.lower() in CONTROL:
            continue
        print(f"  GONE  {n}  {tbl[n][0]['rest'][:80]}")
    for n in sorted(set(doc) & set(tbl)):
        d, entries = doc[n], tbl[n]
        if removed(entries):
            print(f"  BACK  {n} is in the docs but marked Removed")
            continue
        ts = set().union(*(e["scopes"] for e in entries))
        if "ALL" in ts:
            continue
        if d["scopes"] and d["scopes"] != ts and (all_scopes or not d["scopes"] <= ts):
            print(f"  SCOPE {n}: doc={sorted(d['scopes'])} tbl={sorted(ts)}")
        if check_targets:
            tt = set().union(*(e["targets"] for e in entries))
            if d["targets"] and d["targets"] != tt and "ALL" not in tt:
                print(f"  TARGT {n}: doc={sorted(d['targets'])} tbl={sorted(tt)}")


def on_actions():
    print("===== on_actions (From Code: Yes)")
    log = read(DOCS / "on_actions.log")
    doc = {}
    for blk in log.split("--------------------"):
        m = re.search(r"^(\w+):\s*\nFrom Code: (\w+)\s*\nExpected Scope: (\S+)", blk.strip() + "\n", re.M)
        if m:
            doc[m.group(1)] = (m.group(2), m.group(3))
    src = read(TABLES / "on_action.rs")
    tbl = set(re.findall(r"^\s*(\w+)\s*=", src, re.M)) | set(re.findall(r'"(\w+)"', src))
    for n, (code, scope) in sorted(doc.items()):
        if code == "Yes" and n not in tbl:
            print(f"  NEW   {n}  expected scope {scope}")


def modifier_masks(path, dynamic=False):
    """modifiers.log: `name:` ... `  Mask: a`, for either the static or the dynamic modifier types"""
    static, _, generated = read(path).partition("--- Dynamic modifier types ---")
    out, cur = {}, None
    for line in (generated if dynamic else static).splitlines():
        if m := re.match(r"^(\S+):$", line):
            cur = m.group(1)
        elif (m := re.match(r"^  Mask: (.*)$", line)) and cur:
            out[cur] = m.group(1)
    return out


def modifiers():
    print("===== static modifiers (includes script-defined ones from modifier_type_definitions)")
    doc = modifier_masks(DOCS / "modifiers.log")
    src = read(TABLES / "modifs.rs")
    tbl = dict(re.findall(r'\(\s*"([a-z0-9_]+)",\s*(ModifKinds::[A-Za-z]+(?: *\| *ModifKinds::[A-Za-z]+)*),?\s*\)', src))
    print(f"  docs {len(doc)}, table {len(tbl)}; only differences from docs listed")
    for n in sorted(set(doc) - set(tbl)):
        print(f"  DOC-ONLY   {n}  mask={doc[n]}")
    dynamic = modifier_masks(DOCS / "modifiers.log", dynamic=True)
    for n in sorted(set(tbl) - set(doc) - set(dynamic)):
        if not n.endswith("_"):
            print(f"  TABLE-ONLY {n}  {tbl[n]}")
    for n in sorted(set(tbl) & set(doc)):
        kind = tbl[n].replace("ModifKinds::", "")
        if kind.startswith("Unit"):
            kind = "Unit"
        if camel(doc[n]) != kind:
            print(f"  MASK       {n}  doc={doc[n]} tbl={kind}")

    print("===== dynamic modifiers (compared with the `// prefix_$Item$_suffix` comments)")
    patterns = {}
    for p in re.findall(r"^\s*// (\S*\$\w+\$\S*)$", src, re.M):
        patterns[p] = re.compile(re.sub(r"\$\w+\$", r"\\w+", p))
    unknown = [n for n in dynamic if n not in tbl and not any(r.fullmatch(n) for r in patterns.values())]
    for n in sorted(unknown):
        print(f"  DOC-ONLY   {n}  mask={dynamic[n]}")
    for p, r in sorted(patterns.items()):
        if not any(r.fullmatch(n) for n in [*dynamic, *doc]):
            print(f"  TABLE-ONLY {p}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--section", action="append",
                    choices=["triggers", "effects", "iterators", "targets", "on_actions", "modifiers"])
    ap.add_argument("--all-scopes", action="store_true",
                    help="also report entries where tiger allows more scopes than the docs")
    a = ap.parse_args()
    sections = a.section or ["triggers", "effects", "iterators", "targets", "on_actions"]

    trig = parse_md(DOCS / "triggers.log")
    eff = parse_md(DOCS / "effects.log")
    iters = {}
    for src in (trig, eff):
        for n in list(src):
            if m := ITER.match(n):
                if not GEO_ITER.match(m.group(2)) and m.group(2) not in ("false", "list", "log_scopes"):
                    iters.setdefault(m.group(2), src[n])
                del src[n]

    trig_tbl, trig_args = parse_table(TABLES / "triggers.rs")
    eff_tbl, _ = parse_table(TABLES / "effects.rs")
    iter_tbl, _ = parse_table(TABLES / "iterators.rs")
    tgt_tbl, tgt_args = parse_table(TABLES / "targets.rs")

    if "triggers" in sections:
        compare("triggers", trig, trig_tbl, all_scopes=a.all_scopes)
    if "effects" in sections:
        compare("effects", eff, eff_tbl, all_scopes=a.all_scopes)
    if "iterators" in sections:
        compare("iterators", iters, iter_tbl, True, a.all_scopes)
    if "targets" in sections:
        builtin = {"root", "this", "prev", "value", "compare_value", "compare_complex_value", "named_script_value"}
        compare("targets", parse_targets(DOCS / "event_targets.log"), tgt_tbl, True, a.all_scopes,
                known=set(trig_args) | set(tgt_args) | builtin)
    if "on_actions" in sections:
        on_actions()
    if "modifiers" in sections:
        modifiers()


if __name__ == "__main__":
    main()
