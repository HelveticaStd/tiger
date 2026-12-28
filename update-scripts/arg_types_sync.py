#!/usr/bin/env python3
"""Fill in the unknown argument types of GUI datafunctions from the symbols in the game binary.

Usage: arg_types_sync.py

The game's data_types dump does not show argument types, but the Linux binary has symbols such as
CDataCountry::GetCurrentInvolvementIn(CDataStrategicRegion const*). Run data_types.sh first. This
needs `nm` from binutils, and does not start the game.

Only arguments of type Unknown are changed. They are left alone if there is no symbol, if overloads
disagree, or if the C++ type does not match a datatype.

The symbols also show which arguments must be read-only (const) objects and which must be mutable. The
game accepts only the right kind. These are written to data_const_args.rs and data_mutable_args.rs.
"""

import os
import re
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

INCLUDE = Path(__file__).resolve().parent.parent / "tiger-tables/src/vic3/include"
GAME = Path(
    os.environ.get("VIC3_GAME", Path.home() / ".local/share/Steam/steamapps/common/Victoria 3")
)
TABLES = [
    "data_functions.rs",
    "data_promotes.rs",
    "data_global_functions.rs",
    "data_global_promotes.rs",
]
ROW = re.compile(r'(\s*\("(\w+)", (?:([\w()]+), )?Args::Args\(&\[)(.*)(\]\), ([\w()]+)\),)')
ARG = re.compile(r"(?:DType|IType|Choice)\((?:[^()]|\([^()]*\))*\)")
UNKNOWN = "DType(Unknown)"
CPP_TYPES = {
    "int": "int32",
    "unsigned int": "uint32",
    "long": "int64",
    "unsigned long": "uint64",
    "short": "int16",
    "unsigned short": "uint16",
    "signed char": "int8",
    "unsigned char": "uint8",
    "CPdxStringView": "CString",
    "CVector<float, 2>": "CVector2f",
    "CVector<float, 3>": "CVector3f",
    "CVector<float, 4>": "CVector4f",
    "CVector<int, 2>": "CVector2i",
    "CVector<int, 3>": "CVector3i",
    "CVector<int, 4>": "CVector4i",
}


def bare(dtype):
    return re.sub(r"Vic3\((\w+)\)", r"\1", dtype)


def split_params(params):
    parts, depth, start = [], 0, 0
    for i, c in enumerate(params):
        if c in "<([":
            depth += 1
        elif c in ">)]":
            depth -= 1
        elif c == "," and depth == 0:
            parts.append(params[start:i])
            start = i + 1
    return [*parts, params[start:]] if params else []


def load_symbols():
    """Return the parameter lists of each (class, method). The class is empty for free functions."""
    binary = GAME / "binaries/victoria3"
    output = subprocess.run(
        ["nm", "-C", "--defined-only", binary], check=True, capture_output=True, text=True
    ).stdout
    symbols = defaultdict(set)
    for line in output.splitlines():
        if m := re.fullmatch(r"\w+ \w (?:(\w+)::)?(\w+)\((.*)\)(?: const)?", line):
            symbols[m[1] or "", m[2]].add(m[3])
    if not symbols:
        sys.exit(f"no symbols in {binary}")
    return symbols


class Resolver:
    def __init__(self, symbols, datatypes):
        self.symbols = symbols
        self.classes = {cls for cls, _ in symbols}
        self.datatypes = datatypes

    def datatype(self, param):
        """Return the datatype of a C++ parameter, or None if there is no clear match."""
        cpp = re.sub(r"\bconst\b|[*&]", "", param).strip()
        name = CPP_TYPES.get(cpp, cpp)
        if name in self.datatypes:
            return name
        if name.startswith("CData"):
            name = name.removeprefix("CData")
        else:
            name = re.sub(r"^[CSE](?=[A-Z])", "", name)
            # If the datatype is a wrapper like CDataCountry, then CCountry is something else.
            if f"CData{name}" in self.classes:
                return None
        return name if name in self.datatypes else None

    def overloads(self, owner, name, count):
        """Return the parameter lists of the C++ functions that have the right number of parameters."""
        classes = [f"CData{owner}", f"C{owner}", owner] if owner else [""]
        cls = next((c for c in classes if c in self.classes), None)
        overloads = [split_params(p) for p in self.symbols.get((cls, name), ())]
        return [params for params in overloads if len(params) == count]

    def arguments(self, owner, name, count):
        """Return a list of datatypes, with None for the ones that can't be determined."""
        overloads = self.overloads(owner, name, count)
        if not overloads:
            return [None] * count
        result = []
        for params in zip(*overloads):
            types = {self.datatype(p) for p in params}
            result.append(types.pop() if len(types) == 1 else None)
        return result

    def constness(self, owner, name, args):
        """Yield (argument number, "const" or "mutable") for the object arguments where it is known."""
        for n, params in enumerate(zip(*self.overloads(owner, name, len(args)))):
            # If the C++ type is not the datatype's own class, the game converts the argument, and
            # then the symbol does not show what the script must supply.
            if any(f"DType(Vic3({self.datatype(p)}))" != args[n] for p in params):
                continue
            if all(p.strip().endswith("*") for p in params):
                kinds = {"const" if re.search(r"\bconst\s*\*$", p.strip()) else "mutable" for p in params}
                if len(kinds) == 1:
                    yield n, kinds.pop()


def main():
    tables = {name: (INCLUDE / name).read_text().splitlines() for name in TABLES}
    rows = [m for lines in tables.values() for line in lines if (m := ROW.fullmatch(line))]
    datatypes = {bare(t) for m in rows for t in (m[3], m[6]) if t} - {"Unknown", "void"}
    generic = set(re.findall(r'^    "(\w+)",$', GENERIC.read_text(), re.M))
    resolver = Resolver(load_symbols(), datatypes)
    count = Counter()
    constness = {"const": [], "mutable": []}

    for table, lines in tables.items():
        for i, line in enumerate(lines):
            m = ROW.fullmatch(line)
            if not m or not m[4]:
                continue
            args = ARG.findall(m[4])
            found = resolver.arguments(bare(m[3] or ""), m[2], len(args))
            for n, (arg, dtype) in enumerate(zip(args, found)):
                wrapped = dtype and f"DType({dtype if dtype in generic else f'Vic3({dtype})'})"
                if arg == UNKNOWN:
                    count["filled in" if dtype else "still unknown"] += 1
                    args[n] = wrapped or arg
                elif arg.startswith("DType") and dtype:
                    count["known, same" if arg == wrapped else "known, different"] += 1
                    if arg != wrapped:
                        print(f"{m[3] or 'global'} {m[2]} argument {n}: {arg}, symbol {wrapped}")
            lines[i] = m[1] + ", ".join(args) + m[5]
            for n, kind in resolver.constness(bare(m[3] or ""), m[2], args):
                constness[kind].append(f'    ("{m[2]}", {m[3] or "Unknown"}, {n}),\n')
        (INCLUDE / table).write_text("\n".join(lines) + "\n")
    for kind, entries in constness.items():
        entries = sorted(set(entries))
        (INCLUDE / f"data_{kind}_args.rs").write_text("&[\n" + "".join(entries) + "]\n")
        count[f"must be {kind}"] = len(entries)
    for what, n in sorted(count.items()):
        print(f"{what}: {n}")


GENERIC = Path(__file__).resolve().parent.parent / "utils/src/datatypes.rs"

if __name__ == "__main__":
    main()
