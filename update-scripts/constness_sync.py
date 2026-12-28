#!/usr/bin/env python3
"""Regenerate the table of which GUI datafunctions work on read-only (const) objects.

Usage: constness_sync.py [--timeout SECONDS]

The game's data_types dump does not show this, so it is tested with the expression parser of a
headless game. The expressions are only parsed, not executed. Run data_types.sh first. See
game_testing.md for the requirements.

Functions with an argument of unknown type, and functions of types that no tested expression returns
as const, are not in the table.
"""

import argparse
import re
import sys
import tempfile
from collections import defaultdict
from pathlib import Path

sys.dont_write_bytecode = True
import game_test  # noqa: E402

INCLUDE = Path(__file__).resolve().parent.parent / "tiger-tables/src/vic3/include"
LITERALS = {
    "CString": "'x'",
    "int32": "'(int32)1'",
    "uint32": "'(uint32)1'",
    "float": "'(float)1'",
    "CFixedPoint": "'(CFixedPoint)1'",
    "bool": "'(bool)yes'",
}
# Expressions with a known result, to check that the parser is called correctly
CALIBRATION = {
    "GetPlayer.GetRuler.GetFullName": True,
    "GetPlayer.AccessRuler.GetFullName": False,
    "AccessPlayer.GetRuler.GetFullName": True,
    "AccessPlayer.AccessRuler.GetFullName": True,
    "GetPlayer.Self": True,
    "GetPlayer.AccessSelf": False,
    "AccessPlayer.AccessSelf": True,
    "GetPlayer.Nonsense": False,
}


def bare(dtype):
    return re.sub(r"Vic3\((\w+)\)", r"\1", dtype)


def load(name, has_owner):
    """Read a table as (owner, name, call, return type). The call is None if it can't be tested."""
    rows = []
    owner = r"([\w()]+), " if has_owner else "()"
    row = re.compile(r'\s*\("(\w+)", ' + owner + r"Args::Args\(&\[(.*)\]\), ([\w()]+)\),")
    for line in (INCLUDE / name).read_text().splitlines():
        if m := row.match(line):
            args = re.findall(r"(DType|IType|Choice)\(((?:[^()]|\([^()]*\))*)\)", m[3])
            rows.append((m[2], m[1], call_text(m[1], args), m[4]))
    return rows


def call_text(name, args):
    if not args:
        return name
    values = []
    for kind, arg in args:
        if arg == "Unknown":
            return None
        values.append(LITERALS.get(arg, bare(arg) + ".Self") if kind == "DType" else "'x'")
    return f"{name}({', '.join(values)})"


class Parser:
    """Calls CPdxDataFactory::GetDataStatement, which the game uses for every [ ] expression."""

    def __init__(self, game):
        self.game = game
        self.known = {}
        self.construct = self.symbol("_ZN17SPdxDataStatementC2Ev")
        self.destroy = self.symbol("_ZN17SPdxDataStatementD2Ev")
        self.parse = self.symbol(
            "_ZNK15CPdxDataFactory16GetDataStatementERK14CPdxStringViewR17SPdxDataStatementb"
            "P39CPdxDataFactoryMissingStatementCallbackNS_19EDataStatementCacheE"
        )
        instance = self.request("read", self.symbol("_ZN15CPdxDataFactory10_pInstanceE"), "8")
        self.factory = f"{int.from_bytes(bytes.fromhex(instance), 'little'):x}"
        self.text, self.view, self.statement = (
            self.request("alloc", size) for size in ("1000", "20", "200")
        )

    def request(self, *words):
        reply = self.game.request(*words).split("\t")
        if reply[0] != "ok":
            sys.exit(f"{words[:2]}: {reply}")
        return reply[1] if len(reply) > 1 else ""

    def symbol(self, name):
        return self.request("sym", name)

    def valid(self, expression):
        if expression not in self.known:
            text = expression.encode()
            view = int(self.text, 16).to_bytes(8, "little") + len(text).to_bytes(4, "little")
            self.request("write", self.text, (text + bytes(1)).hex())
            self.request("write", self.view, (view + bytes([1, 0, 0, 0])).hex())
            self.request("write", self.statement, bytes(320).hex())
            self.request("call", self.construct, self.statement)
            parsed = self.request(
                "call", self.parse, self.factory, self.view, self.statement, "1", "0", "1"
            )
            self.known[expression] = bool(int(parsed, 16) & 0xFF)
            self.request("call", self.destroy, self.statement)
        return self.known[expression]

    def returned(self, expression, dtype):
        """Whether an expression gives a const or mutable object, or None if that is not known."""
        # Only AccessSelf needs a mutable object. It can't be used for the types that don't have it.
        if not self.valid(f"{bare(dtype)}.AccessSelf") or not self.valid(f"{expression}.Self"):
            return None
        return "mutable" if self.valid(f"{expression}.AccessSelf") else "const"


def classify(parser):
    """Return the sets of (owner, name) that need a mutable object, that always return a const one, and
    that return a const one if they are used on one."""
    needs_mutable, returns_const, keeps_const = set(), set(), set()
    promotes = load("data_promotes.rs", True)
    by_owner = defaultdict(list)
    const = {}  # For each type, an expression that returns a const object

    for _, name, call, dtype in load("data_global_promotes.rs", False):
        if call and parser.returned(call, dtype) == "const":
            returns_const.add(("Unknown", name))
            const.setdefault(dtype, call)
    for owner, name, call, dtype in promotes:
        by_owner[owner].append((name, call, dtype))
        if call and parser.returned(f"{bare(owner)}.{call}", dtype) == "const":
            returns_const.add((owner, name))
            const.setdefault(dtype, f"{bare(owner)}.{call}")

    todo = list(const)
    while todo:
        owner = todo.pop()
        for name, call, dtype in by_owner[owner]:
            if not call or not parser.returned(f"{bare(owner)}.{call}", dtype):
                continue
            expression = f"{const[owner]}.{call}"
            returned = parser.returned(expression, dtype)
            if returned is None:
                needs_mutable.add((owner, name))
            elif returned == "const":
                if (owner, name) not in returns_const:
                    keeps_const.add((owner, name))
                if dtype not in const:
                    const[dtype] = expression
                    todo.append(dtype)

    for owner, name, call, _ in load("data_functions.rs", True):
        if owner in const and call and parser.valid(f"{bare(owner)}.{call}"):
            if not parser.valid(f"{const[owner]}.{call}"):
                needs_mutable.add((owner, name))
            elif (owner, name) in needs_mutable:
                print(f"{owner}.{name}: only the promote needs a mutable object")
                needs_mutable.remove((owner, name))
    return needs_mutable, returns_const, keeps_const


def write(name, functions):
    lines = [f'    ("{function}", {owner}),\n' for owner, function in functions]
    (INCLUDE / name).write_text("&[\n" + "".join(sorted(lines)) + "]\n")
    print(f"{name}: {len(lines)}")


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--timeout", type=int, default=180, help="seconds to wait for the game")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory() as mod:
        (Path(mod) / "common/scripted_guis").mkdir(parents=True)
        game_test.install(mod, [])
    game = game_test.Game(args.timeout)
    try:
        game.start("BEL")
        data_parser = Parser(game)
        for expression, expected in CALIBRATION.items():
            if data_parser.valid(expression) != expected:
                sys.exit(f"unexpected result for {expression}, so the parser can't be trusted")
        needs_mutable, returns_const, keeps_const = classify(data_parser)
    finally:
        game.stop()
    write("data_needs_mutable.rs", needs_mutable)
    write("data_returns_const.rs", returns_const)
    write("data_keeps_const.rs", keeps_const)


if __name__ == "__main__":
    main()
