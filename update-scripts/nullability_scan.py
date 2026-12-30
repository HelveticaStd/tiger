#!/usr/bin/env python3
"""Count in a headless game how often each scope link is set, to find the links that can be null.

Usage: nullability_scan.py [--days N] [--tag BEL] [--timeout SECONDS]

For every object of each kind in SCANS, this checks `exists = LINK` for each link in
event_targets.log that takes no argument. It scans at game start and again after N days, and prints
lines of `KIND: LINK=SET/TOTAL ...`.

A link with SET below TOTAL can be null. SET equal to TOTAL does not prove that a link is always
set, and a TOTAL of 0 says nothing. Run dump_docs.py first after a game update. See game_testing.md
for the requirements.
"""

import argparse
import re
import sys
import tempfile
import time
from pathlib import Path

sys.dont_write_bytecode = True
import game_test  # noqa: E402

DOCS = Path.home() / ".local/share/Paradox Interactive/Victoria 3/docs/event_targets.log"

# Kind of object: its scope type, and the nested iterators that reach all of them.
# Provinces are missing, because `every_province` in a state finds none.
SCANS = {
    "country": ("country", "every_country"),
    "decentralized": ("country", "every_decentralized_country"),
    "character": ("character", "every_character"),
    "exile": ("character", "every_character_in_exile_pool"),
    "void": ("character", "every_character_in_void"),
    "politician": ("character", "every_country every_scope_politician"),
    "general": ("character", "every_country every_scope_general"),
    "admiral": ("character", "every_country every_scope_admiral"),
    "state": ("state", "every_state"),
    "building": ("building", "every_state every_scope_building"),
    "pop": ("pop", "every_state every_scope_pop"),
    "interest_group": ("interest_group", "every_country every_interest_group"),
    "movement": ("political_movement", "every_country every_political_movement"),
    "company": ("company", "every_country every_company"),
    "law": ("law", "every_country every_law"),
    "active_law": ("law", "every_country every_active_law"),
    "amendment": ("amendment", "every_country every_active_law every_scope_amendment"),
    "civil_war": ("civil_war", "every_country every_civil_war"),
    "market": ("market", "every_market"),
    "market_goods": ("market_goods", "every_market every_market_goods"),
    "power_bloc": ("power_bloc", "every_power_bloc"),
    "formation": ("military_formation", "every_country every_military_formation"),
    "unit": ("new_combat_unit", "every_country every_military_formation every_combat_unit"),
    "ship": ("ship", "every_country every_scope_ship"),
    "pact": ("diplomatic_pact", "every_country every_scope_diplomatic_pact"),
    "play": ("diplomatic_play", "every_diplomatic_play"),
    "war": ("war", "every_country every_scope_war"),
    "front": ("front", "every_country every_scope_war every_scope_front"),
    "treaty": ("treaty", "every_treaty"),
    "article": ("treaty_article", "every_treaty every_scope_article"),
    "state_region": ("state_region", "every_state_region"),
    "interest_marker": ("interest_marker", "every_country every_scope_held_interest_marker"),
    "objective": ("ai_regional_objective", "every_country every_scope_regional_objective"),
    "culture": ("culture", "every_country every_primary_culture"),
}


def load_links():
    """Read the links to other objects that take no argument, by scope type."""
    links = {}
    for entry in DOCS.read_text(errors="replace").split("### ")[1:]:
        inputs = re.search(r"^Input Scopes: (.*)$", entry, re.M)
        output = re.search(r"^Output Scopes: (.*)$", entry, re.M)
        if not inputs or not output or "Requires Data: yes" in entry:
            continue
        if re.search("value|color|flag|boolean", output[1]):
            continue
        for scope in inputs[1].split(", "):
            links.setdefault(scope.strip(), []).append(entry.split("\n")[0].strip())
    return links


def scan_effect(kind, links):
    scope, iterators = SCANS[kind]
    iterators = iterators.split()
    lines = [f"set_global_variable = {{ name = ns_{kind}_{x} value = 0 }}" for x in ["total", *links]]
    lines += [f"{iterator} = {{" for iterator in iterators]
    lines.append(f"change_global_variable = {{ name = ns_{kind}_total add = 1 }}")
    for link in links:
        change = f"change_global_variable = {{ name = ns_{kind}_{link} add = 1 }}"
        lines.append(f"if = {{ limit = {{ exists = {link} }} {change} }}")
    lines.append("}" * len(iterators))
    return "\n".join(lines)


def write_mod(mod, links):
    guis = mod / "common/scripted_guis"
    guis.mkdir(parents=True)
    text = ""
    for number in (1, 2):
        done = f"set_global_variable = {{ name = ns_done value = {number} }}"
        effects = "\n".join(scan_effect(kind, links[SCANS[kind][0]]) for kind in SCANS)
        text += f"scan_{number} = {{ scope = country effect = {{\n{effects}\n{done}\n}} }}\n"
    (guis / "scan.txt").write_text(text)


def number(game, name):
    return game.eval(f"[GetGlobalVariable('{name}').GetValue|0]")


def read_counts(game, links):
    return {
        kind: {x: number(game, f"ns_{kind}_{x}") for x in ["total", *links[scope]]}
        for kind, (scope, _) in SCANS.items()
    }


def scan(game, which, links):
    game.execute(f"scan_{which}")
    # The results of an effect become visible some time after it was executed
    game.wait_for("the scan", lambda: number(game, "ns_done") == str(which))
    counts = read_counts(game, links)
    while (again := read_counts(game, links)) != counts:
        counts = again
        time.sleep(1)
    for kind, values in counts.items():
        total = values.pop("total")
        print(f"{kind}:", *(f"{link}={value}/{total}" for link, value in values.items()))


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--days", type=int, default=365, help="days before the second scan")
    parser.add_argument("--tag", default="BEL", help="country to play")
    parser.add_argument("--timeout", type=int, default=3000, help="seconds to wait for the game")
    args = parser.parse_args()

    links = load_links()
    with tempfile.TemporaryDirectory() as directory:
        mod = Path(directory) / "mod"
        write_mod(mod, links)
        game_test.install(mod, ["scan_1", "scan_2"])
    game = game_test.Game(args.timeout)
    try:
        game.start(args.tag)
        print("# at game start")
        scan(game, 1, links)
        if args.days:
            game.advance(args.days)
            print(f"# after {args.days} days")
            scan(game, 2, links)
    finally:
        game.stop()


if __name__ == "__main__":
    main()
