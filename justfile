set shell := ["nu", "-c"]

# Better Politics Mod, used as a real-world test mod
bpm := env("HOME") / "Desktop/Better-Politics-Mod-Vic-3/better-politics-mod"

# List the recipes
default:
    @just --list

# Build vic3-tiger with nix and run it on BPM, paging the reports through bat (extra args go to tiger)
bpm *args:
    nix run .#vic3-tiger -- {{args}} "{{bpm}}" | bat --language=txt --file-name "vic3-tiger: BPM"
