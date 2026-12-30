# vic3 update scripts

Helpers for updating vic3-tiger to a new game version.
Output goes to `update-scripts/out/`.

Paths default to the Steam install and Paradox user dir; override with env vars:

| Variable    | Default                                                        |
|-------------|----------------------------------------------------------------|
| `VIC3_GAME` | `~/.local/share/Steam/steamapps/common/Victoria 3`             |
| `VIC3_USER` | `~/.local/share/Paradox Interactive/Victoria 3`                |

(`VIC3_GAME` is the install root, containing `game/` and `jomini/`.)

## The drill

Before starting, run `./update-scripts/dump_docs.py` to regenerate `docs/` (script_docs) and
`logs/data_types/` with a headless, unmodded game. It needs `~/Projects/vic3-harness` and keeps the
previous files in `out/previous/`.

1. `./update-scripts/game_diff.sh` — what changed in the game between the last two commits of the
   game folder's own git repo. `--full` shows diffs of the schema-relevant files
   (`*.md`, defines, code on_actions, new directories).
2. `./update-scripts/data_types.sh` — regenerate GUI datatype tables. Then run
   `./update-scripts/arg_types_sync.py` to fill in argument types and constness from the symbols in the game binary,
   and `./update-scripts/constness_sync.py` to test in a headless game which of the functions work on
   read-only objects.
3. `./update-scripts/docs_compare.py` — compare triggers/effects/iterators/targets/on_actions/
   static modifiers in `docs/` with tiger's tables. Already-`Removed` entries, control keywords and
   geographic-region iterators are filtered out. Most remaining SCOPE lines are long-standing
   deliberate differences; look for NEW/GONE.
4. `./update-scripts/defines_sync.py` — compare game + jomini defines with `defines.rs`;
   `--apply` adds/removes entries (guessed types are printed for review); run rustfmt afterwards.
   Then run `./update-scripts/define_types_sync.py` to test in a headless game which datatype
   `GetDefine` returns for each define.
5. `./update-scripts/sounds_sync.py` — decode `Master Bank.strings.bank`, compare with `sounds.rs`;
   `--apply` adds/removes entries.
6. Handle data-file changes found in step 1 (new fields, new folders → `Item` in
   `tiger-tables/src/item.rs`, loader in `src/vic3/data/`, and `COMMON_DIRS` in
   `src/vic3/tables/misc.rs`).
7. Bump `LAST UPDATED VIC3 VERSION` headers in the tables touched, and the version string in
   `vic3-tiger/src/lib.rs`.
8. `./update-scripts/vanilla_run.sh --baseline HEAD` — run old and new builds on vanilla and diff
   the reports. `--mod DIR` runs on a mod instead of an empty mod.

Other:

- `report_diff.py OLD.json NEW.json` — diff two `--json` tiger outputs
  (`--changed-files LIST` restricts to files in a list, e.g. from `game_diff.sh --names`).
- `stdt.py BANK` — print all paths in an FMOD `.strings.bank`.
- `game_test.py MOD_DIR` — run script in a headless game and show the errors it logs. See
  `game_testing.md`.
- `nullability_scan.py` — count in a headless game how often each scope link is set, to find the links
  that can be null.
