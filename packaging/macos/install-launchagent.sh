#!/bin/sh
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
EDGE_TEMPLATE="$SCRIPT_DIR/com.hrpc.edge.plist.example"
TRAY_TEMPLATE="$SCRIPT_DIR/com.hrpc.tray.plist.example"
PLIST_DIR="$HOME/Library/LaunchAgents"
EDGE_PLIST="$PLIST_DIR/com.hrpc.edge.plist"
TRAY_PLIST="$PLIST_DIR/com.hrpc.tray.plist"
CACHE_DIR="$HOME/Library/Caches/hrpc"

mkdir -p "$PLIST_DIR" "$CACHE_DIR"
sed "s|__HOME__|$HOME|g" "$EDGE_TEMPLATE" > "$EDGE_PLIST"
sed "s|__HOME__|$HOME|g" "$TRAY_TEMPLATE" > "$TRAY_PLIST"

UID_NUM="$(id -u)"
launchctl bootout "gui/$UID_NUM" "$EDGE_PLIST" 2>/dev/null || true
launchctl bootstrap "gui/$UID_NUM" "$EDGE_PLIST"
launchctl enable "gui/$UID_NUM/com.hrpc.edge" 2>/dev/null || true

launchctl bootout "gui/$UID_NUM" "$TRAY_PLIST" 2>/dev/null || true
launchctl bootstrap "gui/$UID_NUM" "$TRAY_PLIST"
launchctl enable "gui/$UID_NUM/com.hrpc.tray" 2>/dev/null || true

echo "Installed and loaded $EDGE_PLIST and $TRAY_PLIST"
