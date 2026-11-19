#!/usr/bin/env bash
# Launch the RustyGene UI against a throwaway temp copy of the real data.
#
# The real data directory is never opened for writing by the UI, so a crash
# or a bad import inside the app cannot damage your actual database.
#
# Usage:
#   scripts/ui-temp.sh                 # launches: cd app && npm run tauri dev
#   scripts/ui-temp.sh <cmd...>        # runs any command with RUSTYGENE_DATA_DIR set
#
# Source data dir:  ${RUSTYGENE_DATA_DIR:-~/.rustygene}   (CLI default: ~/.rustygene)
# The temp copy path is printed at startup and kept after exit for inspection.
set -euo pipefail

SRC_DIR="${RUSTYGENE_DATA_DIR:-$HOME/.rustygene}"
WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/rustygene-ui.XXXXXX")"

if [ -d "$SRC_DIR" ]; then
    cp -R "$SRC_DIR"/. "$WORK_DIR"/
else
    echo "note: source data dir '$SRC_DIR' does not exist yet; starting with a fresh empty database"
fi

echo "real data (untouched): $SRC_DIR"
echo "temp copy (UI uses this): $WORK_DIR"

cd "$(dirname "$0")/../app"
if [ "$#" -gt 0 ]; then
    RUSTYGENE_DATA_DIR="$WORK_DIR" "$@"
else
    RUSTYGENE_DATA_DIR="$WORK_DIR" npm run tauri dev
fi
