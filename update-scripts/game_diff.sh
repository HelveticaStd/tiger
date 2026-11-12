#!/usr/bin/env bash
# Show what changed between two versions of the game, using the git repo kept in the game folder.
#
# Usage: game_diff.sh [--full | --names] [OLD [NEW]]
#
#   OLD, NEW   commits in the game repo (default: HEAD~1 and HEAD). `git -C "$VIC3_GAME/game" log`
#              lists them; they are named after the game version.
#   (default)  diffstat, excluding gfx, localization, fonts, sound, music.
#   --full     full diff of the schema-relevant files: *.md docs, defines, code on_actions,
#              modifier type definitions, plus the list of added/removed files.
#   --names    just the changed paths (for report_diff.py --changed-files).
#
# Note: sound/ is not tracked in the game repo; use sounds_sync.py for sounds.
set -euo pipefail

GAME="${VIC3_GAME:-$HOME/.local/share/Steam/steamapps/common/Victoria 3}"
MODE=stat
case "${1:-}" in
    --full) MODE=full; shift ;;
    --names) MODE=names; shift ;;
esac
OLD="${1:-HEAD~1}"
NEW="${2:-HEAD}"

cd "$GAME/game"
echo "# $(git log -1 --format=%s "$OLD") -> $(git log -1 --format=%s "$NEW")" >&2
EXCLUDE=(':!gfx' ':!localization' ':!fonts' ':!sound' ':!music')

case "$MODE" in
    stat)
        git diff --stat=200 "$OLD" "$NEW" -- . "${EXCLUDE[@]}"
        echo
        echo "Added/removed files:"
        git diff --name-status --diff-filter=AD "$OLD" "$NEW" -- . "${EXCLUDE[@]}"
        ;;
    names)
        git diff --name-only "$OLD" "$NEW"
        ;;
    full)
        echo "Added/removed files:"
        git diff --name-status --diff-filter=AD "$OLD" "$NEW" -- . "${EXCLUDE[@]}"
        echo
        git diff "$OLD" "$NEW" -- '*.md' common/defines common/on_actions/00_code_on_actions.txt \
            common/modifier_type_definitions common/static_modifiers/00_code_static_modifiers.txt
        ;;
esac
