#!/usr/bin/env bash
set -euo pipefail

echo "=== HRPC Cutover: replacing legacy g-helper-allyx (non-destructive) ==="

# 1. Verify HRPC Edge is alive and healthy BEFORE touching legacy g-helper-allyx.
if ! systemctl --user is-active --quiet hrpc-edge.service; then
    echo "ERROR: hrpc-edge.service is not active. Aborting cutover." >&2
    exit 1
fi
if ! command -v hrpcctl >/dev/null 2>&1; then
    echo "ERROR: hrpcctl not found on PATH. Aborting cutover." >&2
    exit 1
fi
hrpcctl status

# 2. Disable & stop legacy HDMI/dock watcher user unit.
if systemctl --user list-unit-files g-helper-dock-desktop.service >/dev/null 2>&1; then
    systemctl --user disable --now g-helper-dock-desktop.service || true
    echo "Disabled g-helper-dock-desktop.service"
fi

# 3. Disable legacy desktop autostart entry (preserve backup on disk).
AUTOSTART="$HOME/.config/autostart/g-helper-allyx.desktop"
if [[ -f "$AUTOSTART" ]]; then
    mv -f "$AUTOSTART" "${AUTOSTART}.disabled"
    echo "Disabled autostart -> ${AUTOSTART}.disabled"
fi

# 4. Stop running legacy g-helper-allyx processes (keep binary & config as fallback).
if pgrep -x g-helper-allyx >/dev/null 2>&1; then
    pkill -TERM -x g-helper-allyx || true
    for _ in $(seq 1 20); do
        pgrep -x g-helper-allyx >/dev/null 2>&1 || break
        sleep 0.2
    done
    if pgrep -x g-helper-allyx >/dev/null 2>&1; then
        pkill -KILL -x g-helper-allyx || true
    fi
    echo "Stopped legacy g-helper-allyx process(es)"
else
    echo "No running g-helper-allyx process found"
fi

# 5. Restart HRPC hardware ownership modules cleanly so HRPC takes sole control.
for mod in tuning surfaces av; do
    hrpcctl module restart "$mod" >/dev/null || true
done

echo "=== Verifying HRPC ownership ==="
hrpcctl call local tuning.status | grep -E 'cooperating_mode|external_owners|charge_limit_pct|active_mode' || true
echo "Cutover complete. Legacy binary/config kept intact on disk as fallback."
