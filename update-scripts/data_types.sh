#!/usr/bin/env bash
# Regenerate the vic3 GUI datatype tables from the game's data_types dump
# (run `dump_data_types` in the game console first), then show what changed.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(dirname "$HERE")"
USER_DIR="${VIC3_USER:-$HOME/.local/share/Paradox Interactive/Victoria 3}"

cd "$REPO"
cargo run -q -p utils --bin munch-data-types -- --game vic3 \
    --logs "$USER_DIR/logs/data_types" --out tiger-tables/src/vic3/include
git diff --stat -- tiger-tables/src/vic3/include
git diff -- tiger-tables/src/vic3/include | grep '^[-+] ' || true
