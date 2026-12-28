#!/usr/bin/env bash
# Regenerate the vic3 GUI datatype tables from the game's data_types dump
# (run `dump_data_types` in the game console first), then show what changed.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(dirname "$HERE")"
USER_DIR="${VIC3_USER:-$HOME/.local/share/Paradox Interactive/Victoria 3}"

cd "$REPO"
cargo run -q -p utils --bin munch-data-types -- \
    --logs "$USER_DIR/logs/data_types" --out tiger-tables/src/vic3/include

# Infer the datamodel item types and window contexts from the vanilla gui files.
# Start with empty tables, because the old ones may use datatypes that no longer exist.
GAME="${VIC3_GAME:-$HOME/.local/share/Steam/steamapps/common/Victoria 3}"
INCLUDE=tiger-tables/src/vic3/include
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/mod/.metadata"
echo '{"name":"empty","id":"empty","version":"1","supported_game_version":"","short_description":"","tags":[],"relationships":[],"game_custom_data":{}}' \
    > "$WORK/mod/.metadata/metadata.json"
echo '&[]' > "$INCLUDE/data_item_types.rs"
echo '&[]' > "$INCLUDE/data_window_contexts.rs"
TIGER_DUMP_GUI_CONTEXTS=1 cargo run -q --release -p vic3-tiger --bin vic3-tiger -- \
    --game "$GAME" --show-vanilla --json "$WORK/mod" 2> "$WORK/dump.txt" > /dev/null
cargo run -q -p utils --bin munch-gui-contexts -- --dump "$WORK/dump.txt" --out "$INCLUDE"
git diff --stat -- tiger-tables/src/vic3/include
git diff -- tiger-tables/src/vic3/include | grep '^[-+] ' || true
