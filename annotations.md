You can suppress tiger's messages about specific parts of your mod by leaving special comments in your mod files. This can be helpful if tiger is mistaken, or if you just don't want to deal with certain warnings.

### Basic use

To suppress all reports about a specific line, put the comment
```#tiger-ignore```
on the preceding line.

This directive applies to the next line that isn't a comment, and tells tiger not to generate any reports about that line.

### Specifying larger ranges

Use the comment
```#tiger-ignore(block)```
to tell tiger not to generate any reports about the following `{ ... }` enclosed block.

This directive applies to all the lines of the block that starts on the next line that isn't a comment.
It also covers the entire start and end lines of that block. 

Use the comment
```#tiger-ignore(file)```
to tell tiger not to generate any reports about the file containing this comment.

Use the comment pairs ```#tiger-ignore(begin)``` and ```#tiger-ignore(end)```
to tell tiger not to generate any reports about the lines in between.

Begin and end directives can be nested, with each end directive closing the most recent still active begin directive.

### More specific suppression

If you don't want to suppress all reports, you can narrow it down to certain categories:

```#tiger-ignore(key=duplicate-item)```

Or narrow it down to reports containing specific text in their messages:

```#tiger-ignore(text="not defined in history")```

### Combining the above

If you want to specify multiple things between the parentheses, separate them by commas:

```#tiger-ignore(block, key=duplicate-item)```

```#tiger-ignore(file, key=missing-item, text="script value")```

If you specify both key and text, reports that match both of them are suppressed.

You can only specify one key and one text value. If you want to suppress multiple, do it with multiple `tiger-ignore` directives.

You can add key and text to begin directives but not to end directives.

## File types

The directives above will work in script files, gui files, and localization files.

Of course, block directives have no meaning in localization files.

## Injected modifier values

Injecting into an item sums the values of modifiers that appear in the same kind of modifier block in both the original and the injection. This applies to static modifiers, whose whole block is a modifier block, and to modifier blocks inside other items, such as a law's `modifier = { ... }`. To pin down the expected totals, put the comment
```#tiger-inject(modifier_foo = 3, modifier_bar = -0.5)```
on the line before the injected modifier block. For a static modifier, that is the line before the `INJECT:` (or `TRY_INJECT:` / `INJECT_OR_CREATE:`) item. For a modifier block inside another item, it is the line before that block's field.

One comment can list several modifiers of the same block, separated by commas: `#tiger-inject(modifier_foo = 3, modifier_bar = -0.5)` sets an expected total for both `modifier_foo` and `modifier_bar`. Each listed modifier is checked on its own.

For example, if vanilla has `modifier_foo = 2` in a law's `modifier` block and `modifier_foo = 0.5` in its `institution_modifier` block:

```
INJECT:law_example = {
    #tiger-inject(modifier_foo = 3)
    modifier = {
        modifier_foo = 1
    }
    #tiger-inject(modifier_foo = 0.25)
    institution_modifier = {
        modifier_foo = -0.25
    }
}
```

Tiger reports an error when the summed value of a listed modifier differs from the stated total, for example after a game update changes the vanilla value. It also reports a listed modifier that the annotated block doesn't contain, and a `tiger-inject` comment that isn't followed by an injected modifier block. These reports use the key `injected-value`.

When an injection sums a modifier with a value already in the corresponding modifier block and the modifier isn't listed in that block's `tiger-inject` comment, tiger reports it as untidy. Modifiers that the injection adds to the block for the first time aren't reported.

## Contracts

State what must exist when a piece of script runs, and what exists after it:

```
#tiger-requires(scope:target, var:claimant)
#tiger-ensures(scope:winner)
resolve_claim_effect = {
    ...
}
```

Put the comments on the lines before the definition. A target is a scope chain such as `scope:target`, `scope:target.var:claimant` or `power_bloc`. Separate several targets with commas.

`tiger-requires` works before a scripted effect, scripted trigger, script value, event, scripted gui or on_action. Tiger reports callers that may not provide the target, and assumes inside the script that it exists. A named scope or local variable has to be set for certain: saving it in a `random_` iterator, in a `?=` block or in only some branches of an `if` is not enough, unless the caller checks it with `exists`.

`tiger-ensures` works before a scripted effect. Tiger reports the effect if the target may not exist at the end of it, and assumes in the callers that it does.

These reports use the key `contract`. A missing link or variable in a caller of a scripted effect, scripted trigger or script value is reported with the key `null-scope`, and a name that is never set with `strict-scopes`.
## Laws without ideology stances

Tiger reports an ideology that lists some laws of a lawgroup but omits others. To exempt a law from this check, put the comment
```#tiger-no-ideology```
on the line before the law's definition:

```
#tiger-no-ideology
law_example = {
    group = lawgroup_example
}
```

Ideologies can then omit `law_example` without a report. Other laws missing from the same lawgroup are still reported. To exempt a law from the base game, put the comment before an `INJECT:` or `REPLACE:` of that law.

Tiger warns about a `tiger-no-ideology` comment that isn't followed by a law definition, with the key `wrong-use`.
