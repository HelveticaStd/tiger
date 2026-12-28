#!/usr/bin/env python3
"""Regenerate the table of which datatype GetDefine returns for each define.

Usage: define_types_sync.py [--timeout SECONDS]

The type can't be seen from the define's value: many defines that are written as integers are
CFixedPoint. So each define is given to functions that accept only one type, in a headless game.
See game_testing.md for the requirements.

Defines that none of the functions accept, such as lists, are not in the table.
"""

import argparse
import sys
import tempfile
from collections import Counter
from pathlib import Path

sys.dont_write_bytecode = True
import game_test  # noqa: E402
from defines_sync import game_defines  # noqa: E402

TABLE = (
    Path(__file__).resolve().parent.parent
    / "tiger-tables/src/vic3/include/data_define_types.rs"
)
NUMBERS = ["int32", "uint32", "float", "CFixedPoint"]
# For each type, an expression that only gives text if {} has that type
EXPRESSIONS = {t: f"[Add_{t}({{}}, '({t})1')]" for t in NUMBERS} | {
    "CString": "[Concatenate('a', {})]",
    "bool": "[SelectLocalization({}, 'yes', 'no')]",
}
LITERALS = {t: f"'({t})2'" for t in NUMBERS} | {"CString": "'x'", "bool": "'(bool)yes'"}


def accepted_types(game, value):
    return [t for t, expression in EXPRESSIONS.items() if game.eval(expression.format(value))]


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--timeout", type=int, default=180, help="seconds to wait for the game")
    args = parser.parse_args()

    types, unclear = {}, []
    with tempfile.TemporaryDirectory() as mod:
        (Path(mod) / "common/scripted_guis").mkdir(parents=True)
        game_test.install(mod, [])
    game = game_test.Game(args.timeout)
    try:
        game.start("BEL")
        for dtype, literal in LITERALS.items():
            if (accepted := accepted_types(game, literal)) != [dtype]:
                sys.exit(f"{literal} was accepted as {accepted}, so the test can't be trusted")
        for key in sorted(game_defines()):
            group, name = key.split("|")
            accepted = accepted_types(game, f"GetDefine('{group}', '{name}')")
            if len(accepted) == 1:
                types[key] = accepted[0]
            else:
                unclear.append(key)
    finally:
        game.stop()

    lines = [f'    ("{key}", {dtype}),\n' for key, dtype in types.items()]
    TABLE.write_text("&[\n" + "".join(lines) + "]\n")
    print(f"{TABLE.name}: {len(types)}, {dict(Counter(types.values()))}, unclear: {len(unclear)}")


if __name__ == "__main__":
    main()
