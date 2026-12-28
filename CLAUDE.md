# CLAUDE.md

Tiger is a Rust validator for Victoria 3 mods. The library (`src/`, with tables in
`tiger-tables/`) holds the validation logic; `vic3-tiger/` holds the command-line
applications. Support for the other Paradox games has been
removed; don't reintroduce per-game code or feature flags. This file is mainly an orientation for **updating vic3-tiger to a new Victoria 3 version**.

## Working rules

- Don't commit; the maintainer commits. When asked to "list" or "sort" reports, report findings
  and wait for confirmation before changing tiger.
- Work isn't finished until all clippy warnings are resolved. GitHub uses the latest stable Rust,
  which has more lints than the one in `nix develop`. This must print no warnings:
  `nix develop -c nix shell github:oxalica/rust-overlay#rust -c cargo clippy --release --workspace --all-targets --all-features`
- The repo is colocated with **jj** (`.jj/`). jj auto-tracks new files, which shows as `A`
  (intent-to-add) in `git status`. Consequences:
  - `git stash` fails on intent-to-add files. To build a baseline, use a `git worktree`
    (`update-scripts/vanilla_run.sh --baseline HEAD` does this). Never touch the user's index.
  - Add `.gitignore` entries *before* creating files meant to be ignored, or run
    `jj file untrack <path>` afterwards.
- Deliberate choices not to undo: `benefitted_from_wargoal`/`victim_of_wargoal` are intentionally
  absent from the `on_won_war` on_action table.

## Building and checking

```sh
# library check (there are no game feature flags any more)
cargo check --lib
# whole workspace incl. the binary
cargo check --workspace --all-targets
cargo build -p vic3-tiger --release
# format (rustfmt.toml: use_small_heuristics = Max)
nix-shell -p rustfmt --run 'rustfmt --edition 2024 <files>'
# tests
cargo test --lib
```

## Where things are (vic3)

| What | Where |
|---|---|
| Version string checked against the game | `vic3-tiger/src/lib.rs` (`"1.15.3 (Ivan-Chai)"`) |
| Triggers, effects, event targets, iterators | `src/vic3/tables/{triggers,effects,targets,iterators}.rs` |
| Triggers/targets that take an argument, `name(arg)` | 4-tuples in a separate table near the end of `triggers.rs`, and in `targets.rs` |
| On_action scopes | `src/vic3/tables/on_action.rs` (a script-format string) |
| Defines | `src/vic3/tables/defines.rs` (game **and** `jomini/` defines) |
| Sound events | `src/vic3/tables/sounds.rs` |
| Engine modifiers | `src/vic3/tables/modifs.rs` |
| Known `common/` folders | `COMMON_DIRS` in `src/vic3/tables/misc.rs` (else "file in unexpected directory") |
| GUI datatypes (generated) | `tiger-tables/src/vic3/include/` |
| Item types and their folders | `tiger-tables/src/item.rs` (enum + path match) |
| Data-file validators | `src/vic3/data/*.rs` (registered in `src/vic3/data/mod.rs`) |
| Event validation | `src/vic3/events.rs` |
| Shared vic3 helpers | `src/vic3/validate.rs` (e.g. `validate_dlc_or_list`) |

Each table has a `// LAST UPDATED VIC3 VERSION x.y.z` header; bump it on the tables you re-sync.

Useful `Validator` methods for game changes: `replaced_field(old, "new")` for renamed or replaced
fields (reports an error pointing to the replacement), `ban_field(name, || "where it's allowed")`,
`field_choice`, `field_list_choice`, `field_validated` (value-or-block fields).

## Inputs on this machine

- **Game install** (stable): `~/.local/share/Steam/steamapps/common/Victoria 3`, with `game/` and
  `jomini/`. `game/` is **its own git repo with one commit per game version** (`git log` shows
  e.g. `1.15`, `1.15.1`). Diffing those commits is the most reliable way to see what changed.
  `sound/` is not tracked there.
- **Script docs**: `~/.local/share/Paradox Interactive/Victoria 3/docs/` (`triggers.log`,
  `effects.log`, `event_targets.log`, `on_actions.log`, `modifiers.log`). Regenerate them
  headless with `update-scripts/dump_docs.py`. They can contain invalid UTF-8: use `grep -a`,
  decode with `"replace"`.
- **GUI datatype dumps**: `~/.local/share/Paradox Interactive/Victoria 3/logs/data_types/`.
- `common/**/*.md` files in the game are Paradox's own schema docs; diffs to them announce new
  fields.

## Update workflow

Local helper scripts live in `update-scripts/`.

1. **See what changed**: `update-scripts/game_diff.sh` (diffstat between the last two game
   commits), `--full` for `.md` docs, defines and code on_actions. Read diffs of data folders for
   new fields; note new and removed folders.
2. **Datatypes**: `update-scripts/data_types.sh`, which wraps
   `cargo run -p utils --bin munch-data-types -- --game vic3 --logs <data_types> --out tiger-tables/src/vic3/include`.
3. **Docs vs tables**: `update-scripts/docs_compare.py`. Look at NEW/GONE. Most SCOPE/TARGT
   lines are long-standing deliberate differences (e.g. `type`, `province` iterator, `yes`/`no`).
   `modifiers.log` "static" types include script-defined ones from `modifier_type_definitions`,
   so it's noisy; the game diff of `modifier_type_definitions` is the better signal.
   `on_deactivate_link` (doc'd, "Does not appear") is intentionally not in the table.
4. **Defines**: `update-scripts/defines_sync.py [--apply]`, then rustfmt. Item-typed defines
   can't be guessed; check what it prints.
5. **Sounds**: `update-scripts/sounds_sync.py [--apply]`. It decodes the FMOD STDT string table
   of `game/sound/banks/Master Bank.strings.bank`.
6. **Data-file changes**: add fields to the validators in `src/vic3/data/`. A new `common/`
   folder needs: an `Item` variant and path in `tiger-tables/src/item.rs`, a loader module in
   `src/vic3/data/` (copy a small one like `ai_regional_objectives.rs`), a `pub mod` line, and an
   entry in `COMMON_DIRS`. Vanilla usage sometimes reveals undocumented forms (e.g. a trigger used
   as `x.trigger(arg)` needs an entry in the argument tables too).
7. **Version**: bump the headers and the version string in `vic3-tiger/src/lib.rs`.
8. **Verify**: compile the workspace, run the tests, rustfmt the changed files, then
   `update-scripts/vanilla_run.sh --baseline HEAD`. This runs the old and new builds on vanilla via
   an empty mod (`--show-vanilla --json`) and diffs the reports. Expect only removals. Restrict
   to files the patch touched with `report_diff.py --changed-files` (paths from
   `game_diff.sh --names`) to spot new vanilla mistakes vs. things still unhandled.
   Also run it on the Better Politics mod against `@-`:
   `update-scripts/vanilla_run.sh --baseline <@- commit id> --mod ~/Desktop/Better-Politics-Mod-Vic-3/better-politics-mod`
   (the script takes a git rev; get it with `jj log -r @- --no-graph -T commit_id`).

## Testing script in the game

To find out how the game treats a piece of script, run it headless with
`update-scripts/game_test.py <mod dir>`. It prints the errors the game logs for each test. Read
`update-scripts/game_testing.md` first: it explains how to write tests and which failures the game
does not log. Do this before adding or changing a check whose in-game behavior is uncertain.

## Interpreting vanilla reports

- Report counts vary run to run: some scope and variable deductions depend on validation order
  (e.g. `var:current_expedition_location_var`, `scope:current_expedition_location`, `ROOT` in
  treaty articles). Ignore those when diffing.
- Before calling a report a false positive, check vanilla itself. Many are genuine vanilla
  mistakes. Examples found so far: wrong sound path folders in `gui/map_markers.gui`, GUI
  properties written without `=` (`size { .. }`, `text ".."`), duplicate `dlc` fields in events,
  progress bars with both `default` and `default_bad`, `set_ideology` with interest group
  ideologies on IG leaders (`agitators_law_events.txt`, `heavenly_kingdom_events.txt`; the game
  accepts it but it is virtually never intended).
- To check whether a vanilla mistake is new, use the game's git history
  (`git -C <game>/game show <commit>:<path>`).
- `add_modifier`'s `multiplier` is evaluated with `this` = root (a game bug tiger models in
  `ScopeContext::get_multiplier_context`), but saved scopes from the surrounding context remain
  available.
