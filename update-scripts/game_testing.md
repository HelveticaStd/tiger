# Testing script in the game

`game_test.py` runs script in a headless Victoria 3 and shows the errors the game logs for it. Use
it to settle how the game treats a construct before adding or changing a check. Vanilla script is
often buggy, so its use of a construct does not show that the construct works.

## Requirements

- The native Linux game, in the Steam library or at `$VIC3_GAME`.
- `~/Projects/vic3-harness`, or its location in `$VIC3_HARNESS`. Its `shim/v3shim.c` is preloaded
  into the game and accepts requests over a socket. After a game update it may need fixing first.
- `steam-run`, `cc` and `python3`.

## Running tests

Write a mod directory. Each key in `common/scripted_guis/*.txt` is a test, run with the player
country as root:

```
unset_scope = {
    scope = country
    effect = { scope:x = { add_treasury = 1 } }
}
guarded = {
    scope = country
    effect = {
        if = {
            limit = { exists = scope:x }
            debug_log = "then"
        }
        else = { debug_log = "else" }
    }
}
```

Add scripted effects, triggers, events, on_actions and localization in their usual folders. Then:

```sh
update-scripts/game_test.py /path/to/mod                 # all tests
update-scripts/game_test.py /path/to/mod guarded         # one test
update-scripts/game_test.py /path/to/mod --days 3        # let delayed events fire
update-scripts/game_test.py /path/to/mod --eval "[GetPlayer.GetNameNoFormatting]"
```

For each test it prints `ERROR` or `clean`, the errors, and the `debug_log` lines. Errors from
loading the mod come first, and errors during `--days` are under `later`. The game's user directory
is `~/.cache/tiger-game-test`, with the full logs in `logs/`. It is replaced on every run.

## Designing tests

- Include a control: a variant that must log an error, and one that must not.
- Put a `debug_log` in every branch. `clean` means nothing if the line in question never ran.
- Make both branches reachable. `always = yes` never reaches the `else`; use a global variable and
  run the test once with it and once without.
- An unset `scope:x = { ... }` still runs its block, with no scope as `this`.
- Some failures are silent. The game logs nothing for reading a list that was never created, for
  `set_variable` with an unset scope as its value, or for an unset scope in localization, which
  becomes empty text. Check the outcome with `debug_log` or `--eval` instead.
- `[SCOPE...]` in a `debug_log` is empty even for a set scope. Evaluate the tooltip instead:
  `--eval "[GetScriptedGui('name').BuildTooltip(GuiScope.SetRoot(GetPlayer.MakeScope).End)]"`.
- Event options do not run by themselves. Put the script in `immediate` where possible.
- Malformed script can crash the game while it loads. Test it in a mod of its own.

Then run tiger on the same script and compare. Scripted GUIs are validated without strict scopes, so
put the script in a decision's `when_taken` for that.
