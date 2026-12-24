set shell := ["nu", "-c"]

# Better Politics Mod, used as a real-world test mod
bpm := env("HOME") / "Desktop/Better-Politics-Mod-Vic-3/better-politics-mod"

# List the recipes
default:
    @just --list

# Build vic3-tiger with nix and run it on BPM, paging the reports through bat (extra args go to tiger)
bpm *args:
    nix run .#vic3-tiger -- {{args}} "{{bpm}}" | bat --language=txt --file-name "vic3-tiger: BPM"

# Release a new version: bump, commit, tag and push (VERSION defaults to the next YY.M.PATCH)
release version="":
    #!/usr/bin/env nu
    jj git fetch
    if (jj log --no-graph -r @ -T empty) != "true" {
        error make --unspanned { msg: "the working copy has changes, commit them first" }
    }
    if (jj log --no-graph -r "main & ::@" -T commit_id | is-empty) {
        error make --unspanned { msg: "the working copy is not on top of main" }
    }

    let old = open Cargo.toml | get package.version
    let new = if "{{version}}" != "" { "{{version}}" } else {
        let month = date now | format date "%y.%-m"
        let patch = if ($old | str starts-with $"($month).") { ($old | split row "." | last | into int) + 1 } else { 0 }
        $"($month).($patch)"
    }
    if $new !~ '^\d+\.\d+\.\d+$' {
        error make --unspanned { msg: $"($new) is not a MAJOR.MINOR.PATCH version" }
    }
    let tag = $"v($new)"
    if $tag in (jj tag list -T 'name ++ "\n"' | lines) {
        error make --unspanned { msg: $"($tag) already exists" }
    }

    print $"Releasing ($old) -> ($new) with these unpushed commits:"
    jj log --no-pager -r "main@origin..@-"
    if (input $"Push ($tag) to GitHub? [y/N] ") != "y" { exit 1 }

    ./update-versions.sh $new
    cargo update --workspace
    jj commit -m $"($new) release"
    jj bookmark set main -r @-
    jj tag set $tag -r @-
    jj git push --bookmark main --tag $tag
