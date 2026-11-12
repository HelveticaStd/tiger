#!/usr/bin/env bash
# Run vic3-tiger on vanilla (via an empty mod) or on a mod, optionally comparing with a baseline
# build of another git revision.
#
# Usage: vanilla_run.sh [--baseline REV] [--mod DIR] [--game ROOT] [--skip-build]
#
#   --baseline REV  also build REV (e.g. HEAD) in a temporary worktree, run it, and diff the reports.
#                   Uses a worktree so the working tree and index are never touched (git stash
#                   fails with intent-to-add files).
#   --mod DIR       run on this mod instead of an empty mod (without --show-vanilla).
#   --game ROOT     game install root (default $VIC3_GAME or the Steam install).
#   --skip-build    use the existing release binaries.
#
# Output: update-scripts/out/{current,baseline}.json
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(dirname "$HERE")"
OUT="$HERE/out"
GAME="${VIC3_GAME:-$HOME/.local/share/Steam/steamapps/common/Victoria 3}"
BASELINE=""
MOD=""
BUILD=1

while [ $# -gt 0 ]; do
    case "$1" in
        --baseline) BASELINE="$2"; shift 2 ;;
        --mod) MOD="$2"; shift 2 ;;
        --game) GAME="$2"; shift 2 ;;
        --skip-build) BUILD=0; shift ;;
        *) sed -n '2,15p' "$0"; exit 1 ;;
    esac
done

mkdir -p "$OUT"
if [ -z "$MOD" ]; then
    MOD="$OUT/emptymod"
    mkdir -p "$MOD/.metadata"
    cat > "$MOD/.metadata/metadata.json" <<'EOF'
{"name":"empty","id":"empty","version":"1","supported_game_version":"","short_description":"","tags":[],"relationships":[],"game_custom_data":{}}
EOF
    FLAGS=(--show-vanilla)
else
    FLAGS=()
fi

build() { # $1 = source dir, $2 = target dir
    (cd "$1" && CARGO_TARGET_DIR="$2" nix-shell -p pkg-config openssl --run 'cargo build -q -p vic3-tiger --release')
}

run() { # $1 = binary, $2 = output json
    "$1" --game "$GAME" "${FLAGS[@]}" --json "$MOD" > "$2" 2> "${2%.json}.log"
    echo "$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))))' "$2") reports -> $2"
}

if [ "$BUILD" = 1 ]; then
    echo "building current tree..."
    build "$REPO" "$REPO/target"
fi
run "$REPO/target/release/vic3-tiger" "$OUT/current.json"

if [ -n "$BASELINE" ]; then
    if [ "$BUILD" = 1 ]; then
        echo "building $BASELINE..."
        WT="$OUT/baseline-src"
        git -C "$REPO" worktree remove --force "$WT" 2>/dev/null || true
        git -C "$REPO" worktree add -q --detach "$WT" "$BASELINE"
        trap 'git -C "$REPO" worktree remove --force "$WT"' EXIT
        build "$WT" "$OUT/baseline-target"
    fi
    run "$OUT/baseline-target/release/vic3-tiger" "$OUT/baseline.json"
    python3 "$HERE/report_diff.py" "$OUT/baseline.json" "$OUT/current.json"
fi
