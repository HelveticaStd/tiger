# The `--serve` protocol

`vic3-tiger --serve <MODPATH>` keeps running and checks the mod each time it's asked to. It also answers questions about the mod, for example where an item is defined. `tiger-lsp` uses it to show reports in an editor.

The protocol can change in any release, so use a client that was made for the same version.

## Overview

Write requests to stdin and read responses from stdout. Each one is JSON on a single line, in UTF-8. Progress messages and errors go to stderr.

There are two kinds of requests:

- A **check** loads and validates the whole mod.
- A **query** is answered from the results of an earlier check.

This is a session with one check and one query. `>>` marks requests and `<<` marks responses:

```
>> {"unsaved":{}}
<< {"reports":[...],"scopes":{...}}
<< {"indexed":true}
>> {"id":1,"definition":{"path":"/mod/common/scripted_effects/test.txt","line":2,"column":26,"word":"law_monarchy"}}
<< {"id":1,"definitions":[{"path":"/game/common/laws/00_governance_principles.txt", ...}]}
```

Other options such as `--game`, `--config`, `--unused` and `--suppress` work as usual. `--vanilla` and `--consolidate` can't be combined with `--serve`.

The `.conf` file and the mod's metadata are read again for every check. The `--suppress` file is only read at the start.

## Checks

| Field | Meaning |
| --- | --- |
| `unsaved` | Required. An object with the contents of files that have unsaved changes, by full path. |
| `first` | Optional. The full path of a file to check before the others. See [Previews](#previews). |

`unsaved` replaces the contents from the previous request, so list all unsaved files every time. It only applies to files that exist on disk, and not to CSV files. If the file on disk starts with a byte order mark, you can leave it out of the contents.

All other files are read from disk. Parsed files are kept in memory, and parsed again when they change. This makes the first check the slowest one.

### Result

Every check has exactly one final response, and these are in the order of the requests. It is `null` if the check was canceled. Otherwise it's an object:

| Field | Meaning |
| --- | --- |
| `reports` | The array of reports, in the same format as with `--json`. Reports that tiger can fix also have a `fix`. |
| `scopes` | The scope types of script blocks, by the full path of the file. |

The `fix` of a report is an object with one field:

| Field | Meaning |
| --- | --- |
| `annotate_inject` | An array of modifier names and totals, for example `[["country_prestige_add","15"]]`. Add those that are missing to the `#tiger-inject` annotation of the modifier block that contains the first location. |
| `replace` | An object with the text `old` and the array of texts `new`, for example `{"old":"is_heir","new":["is_heir_of_own_country"]}`. Replace `old` at the first location with one of the `new` texts. If there is more than one, let the user choose. Don't change anything if the text there is not `old`. |
| `use_question_mark` | An object with the text `link`, for example `{"link":"c:GER"}`. Change the `=` after the scope chain at the first location to `?=`. `link` is the part of the chain that starts there. |
| `guard` | An object, for example `{"key":"set_variable","word":"c:GER.ruler","condition":"exists = c:GER.ruler","is_trigger":false,"default":null}`. Check the `condition` before the innermost `key = ...` that contains the first location. Put it in an `if` with a `limit` for an effect, and in an `AND` if `is_trigger` is true. `word` is the whole word at that location. If `default` is not `null`, then it's an effect that makes the condition true. Let the user choose between the check and using that effect first if the condition is false. |
| `use_local_variable` | An object with the `name` of a global variable and the number of `places` that use it, for example `{"name":"total","places":4}`. Change it to a local variable everywhere in the file. Don't change anything if the file does not have that number of uses. |

Each entry in `scopes` has the `line` and `column` of a block's opening brace, and the scope types of `this` in the block as text in `scopes`. Blocks are left out if they could have more than three scope types.

### Canceling

A new check cancels the ones before it that aren't done. If one of those is working on a [preview](#previews), it's canceled after that. There is no other way to cancel a check. The canceled ones still get their response:

```
>> {"unsaved":{}}
>> {"unsaved":{}}
<< null
<< {"reports":[...],"scopes":{...}}
```

A check that was almost done can still have a complete result, so count the responses to know which check each one belongs to. Queries don't cancel anything.

### Previews

If a check has a `first` file, there can be an extra response before the final one, with the reports from validating only that file:

```
>> {"unsaved":{},"first":"/mod/common/scripted_effects/test.txt"}
<< {"preview":[...]}
<< {"reports":[...],"scopes":{...}}
```

A preview can also include reports about other files, but those are incomplete, so ignore them. Problems that depend on how other files use the items are missing from it. The final response has all reports, so it replaces the preview.

The data from the latest complete check is kept in memory, so that most script files can be previewed without loading the rest of the mod again. Changes to other files after that check make this impossible until the next complete check. Previews of localization, gui and model files always wait for the mod to be loaded. Use `--low-memory` to not keep the data. Then all previews wait for that.

There is no preview:

- until a check has been completed, because it needs the variable types from an earlier check
- if the file isn't one of the loaded files
- if there is already a newer check when this one starts

A check can also be canceled after its preview. Then its final response is `null`.

## Queries

A query has an `id`, which is a nonnegative integer that you choose, and one question. The answer has the same `id`.

Queries are answered right away, also during a check. An answer can therefore come between the other responses.

The answers are based on an index of the mod, which is made after each complete check. `{"indexed":true}` means that queries are now answered from the new index. There is one such response for each complete check, in the same order. It can come after the responses to later checks. Before the first one, `definition` and `hover` find nothing, and the other two only know the names that are built into the game.

Lines and columns in queries and answers refer to the files as they were in the check that the index was made from. If a file has been edited since then, convert the positions.

### `definition` and `hover`

Both ask about one place in a file:

| Field | Meaning |
| --- | --- |
| `path` | The full path of the file. |
| `line`, `column` | The place in the file. |
| `word` | The word at that place. It's looked up by name if tiger doesn't know what the place refers to. |
| `expression` | Optional, and only used by `hover`. If the word is in a datafunction expression such as `[GetPlayer.GetName]`, this is the text from the `[` to the end of the word. |

The answer to `definition` has an array `definitions`:

| Field | Meaning |
| --- | --- |
| `path` | The full path of the file. |
| `local` | The path inside the game or mod. |
| `vanilla` | Whether it's in the base game or a DLC. |
| `line`, `column` | Where the name starts. The line is 0 if the definition is the whole file. |
| `length` | The number of characters in the name. |

The answer to `hover` has an array `symbols`:

| Field | Meaning |
| --- | --- |
| `kind` | For example `law type` or `global variable`. |
| `name` | The name of the item or variable. |
| `text` | The localization for the name, or `null`. |
| `value` | The scope types of a variable's value, or `null`. |
| `signature` | The arguments and return type of a datafunction, or `null`. |
| `definitions` | The same as in the answer to `definition`. |

### `completion`

This asks for names that fit at the cursor:

```
>> {"id":4,"completion":{"path":"/mod/common/scripted_effects/test.txt","blocks":[{"key":"test_effect","line":1,"column":15}],"field":"activate_law","typed":"law_type:law_mon"}}
<< {"id":4,"completions":{"start":9,"items":[{"name":"law_monarchy","kind":"law type","text":null,"signature":null}, ...]}}
```

| Field | Meaning |
| --- | --- |
| `path` | The full path of the file. |
| `blocks` | The blocks that contain the cursor, outermost first. |
| `field` | The key of the field if the cursor is at its value, otherwise `null`. |
| `typed` | The part of the word that is before the cursor. In a datafunction expression, it's the text from the `[` to the cursor, and then `blocks` and `field` are not used. |

Each block has these fields:

| Field | Meaning |
| --- | --- |
| `key` | The key of the block, or an empty string if it has none. |
| `line`, `column` | The place of the opening brace. Use 0 for the line if the block is new since the check. |

In the answer, the names replace what was typed after the first `start` characters. The list can have names that don't match what was typed, so filter it in the client. It has at most 500 names. `text` is the localization for the name, or `null`. `signature` has the arguments and return type of a datafunction, or is `null`.

### `highlight`

This asks what the words of a script are, for syntax highlighting:

```
>> {"id":5,"highlight":{"path":"/mod/common/scripted_effects/test.txt","blocks":[{"parent":null,"key":"test_effect","line":1,"column":15}],"words":[{"block":0,"field":"activate_law","text":"law_type:law_monarchy"}]}}
<< {"id":5,"highlights":[{"word":0,"start":0,"length":8,"kind":"scope","definition":false},{"word":0,"start":9,"length":12,"kind":"item","definition":false}]}
```

`blocks` has all blocks of the file, with the same fields as for `completion`. `parent` is the index in `blocks` of the block around it, or `null`. Put each block after its parent.

`words` has the words to describe:

| Field | Meaning |
| --- | --- |
| `block` | The index of the block that contains the field, or `null` if it's not in a block. |
| `field` | The key of the field if the word is its value or is in a list that is its value. It's `null` if the word is itself a key. |
| `text` | The word. In gui and localization files it can be text with datafunction expressions. Only the parts of the expressions are described then. |

The answer has an array `highlights`. A word can have several entries, one for each part of a scope chain. Unknown names have none.

| Field | Meaning |
| --- | --- |
| `word` | The index in `words`. |
| `start`, `length` | The part of the word, in bytes of UTF-8. |
| `kind` | One of the kinds below. |
| `definition` | Whether the name is defined here. |

| Kind | Meaning |
| --- | --- |
| `scope` | A part of a scope chain, such as `root` or `law_type` |
| `builtin` | A trigger or effect of the game |
| `scripted` | A scripted effect, trigger, value, list or modifier |
| `control` | An iterator, a trigger or effect that contains others, or a prefix such as `REPLACE` |
| `field` | Another key |
| `item` | The name of another item |
| `variable` | The name of a variable |
| `named_scope` | A name made with `save_scope_as` |
| `choice` | One of a fixed list of values, such as `yes` |
| `localization` | A localization key |
| `text` | Text in a datafunction expression that is not a known name |

In datafunction expressions, `scope` is a function that has another one after it, `builtin` is the last function, `item` is a datatype, and `control` is the formatting code.

## Lines and columns

Lines and columns start at 1, and columns count characters (Unicode code points). In localization files, a byte order mark counts as the first character of line 1.

## Stopping and errors

Close stdin to stop the process. It first finishes the check in progress, and then exits with status 0. The `indexed` response for that check can be missing. You can also kill the process at any time.

The process exits with status 1 and an error on stderr if:

- a request is invalid. This also cancels the check in progress.
- the mod can't be loaded, for example because its metadata file is missing or invalid.

To continue after an error, start a new process.

## `--serve-syntax`

`vic3-tiger --serve-syntax <MODPATH>` checks the syntax of one file for each request, without loading the rest of the mod. It's a separate process, so `tiger-lsp` can show syntax errors while a check is in progress.

```
>> {"path":"/mod/common/scripted_effects/test.txt","contents":"a = {\n"}
<< [{"key":"brace-error","message":"opening { was never closed", ...}]
```

Both fields are required. `path` is the full path of a file in the mod, and starts with `<MODPATH>` exactly as it was given on the command line. The response is the array of reports from parsing the file. It's empty for files that tiger doesn't parse.

Every request has one response, in the same order. Requests are not canceled by later ones.
