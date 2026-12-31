#!/bin/sh
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
TEMPLATE="$SCRIPT_DIR/com.hrpc.edge.plist.example"
PLIST_DIR="$HOME/Library/LaunchAgents"
PLIST_DST="$PLIST_DIR/com.hrpc.edge.plist"
CACHE_DIR="$HOME/Library/Caches/hrpc"

mkdir -p "$PLIST_DIR" "$CACHE_DIR"
sed "s|__HOME__|$HOME|g" "$TEMPLATE" > "$PLIST_DST"

UID_NUM="$(id -u)"
launchctl bootout "gui/$UID_NUM" "$PLIST_DST" 2>/dev/null || true
launchctl bootstrap "gui/$UID_NUM" "$PLIST_DST"
launchctl enable "gui/$UID_NUM/com.hrpc.edge" 2>/dev/null || true
echo "Installed and loaded $PLIST_DST"
