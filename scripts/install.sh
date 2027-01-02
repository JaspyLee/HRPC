#!/usr/bin/env sh
# One-command Linux / Raspberry Pi / macOS bootstrap installer for HRPC.
# Downloads signed release binaries from GitHub Releases, installs to ~/.local/bin,
# seeds a starter hrpc.toml ONLY if absent, sets up systemd --user (Linux) or LaunchAgent (macOS),
# starts hrpc-edge, and prints the /welcome wizard URL + optional Tailscale HTTPS command.
set -eu

REPO="${HRPC_REPO:-JaspyLee/HRPC}"
TAG="${HRPC_TAG:-latest}"
BIN_DIR="${HRPC_BIN_DIR:-$HOME/.local/bin}"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS/$ARCH" in
  Linux/x86_64)   TARGET="x86_64-unknown-linux-gnu"; CFG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/hrpc"; DEF_PRIO=40; IS_RPI=0 ;;
  Linux/aarch64|Linux/arm64) TARGET="aarch64-unknown-linux-musl"; CFG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/hrpc"; DEF_PRIO=20; IS_RPI=1 ;;
  Darwin/arm64)   TARGET="aarch64-apple-darwin"; CFG_DIR="$HOME/Library/Application Support/hrpc"; DEF_PRIO=10; IS_RPI=0 ;;
  *)
    echo "Unsupported platform: $OS/$ARCH" >&2
    exit 1
    ;;
esac

if [ "$TAG" = "latest" ]; then
  BASE="https://github.com/$REPO/releases/latest/download"
else
  BASE="https://github.com/$REPO/releases/download/$TAG"
fi

echo "==> Installing HRPC for $TARGET from $BASE"
mkdir -p "$BIN_DIR" "$CFG_DIR"

if [ "$IS_RPI" -eq 1 ]; then
  BINS="hrpc-edge hrpcd hrpcctl"
else
  BINS="hrpc-edge hrpcd hrpcctl hrpc-tray hrpc-ui-glass"
fi

for bin in $BINS; do
  url="$BASE/$bin-$TARGET"
  dest="$BIN_DIR/$bin"
  echo "==> Downloading $bin..."
  if curl -fsSL "$url" -o "$dest.tmp"; then
    chmod +x "$dest.tmp"
    mv "$dest.tmp" "$dest"
  else
    rm -f "$dest.tmp"
    echo "    [skip] $bin not available for $TARGET"
  fi
done

CFG_PATH="$CFG_DIR/hrpc.toml"
if [ ! -f "$CFG_PATH" ]; then
  NODE_NAME="$(hostname -s 2>/dev/null || hostname || echo my-node)"
  OS_LOW="$(echo "$OS" | tr '[:upper:]' '[:lower:]')"
  cat > "$CFG_PATH" <<EOF
[node]
name = "$NODE_NAME"
tags = ["$OS_LOW", "$ARCH"]

[mesh]
listen = "0.0.0.0:7472"

[mesh.discovery]
tailscale = true
mdns = true

[web]
enabled = true
hub_priority = $DEF_PRIO
EOF
  echo "==> Created starter config: $CFG_PATH"
else
  echo "==> Existing config preserved: $CFG_PATH"
fi

# Register background service
if [ "$OS" = "Linux" ] && command -v systemctl >/dev/null 2>&1; then
  SVC_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
  mkdir -p "$SVC_DIR"
  cat > "$SVC_DIR/hrpc-edge.service" <<EOF
[Unit]
Description=HRPC Edge Router
After=network-online.target

[Service]
ExecStart=$BIN_DIR/hrpc-edge
Restart=always
RestartSec=3

[Install]
WantedBy=default.target
EOF
  systemctl --user daemon-reload || true
  systemctl --user enable --now hrpc-edge.service || true
  echo "==> Installed & started systemd user service: hrpc-edge.service"
elif [ "$OS" = "Darwin" ]; then
  LA_DIR="$HOME/Library/LaunchAgents"
  PLIST="$LA_DIR/com.hrpc.edge.plist"
  mkdir -p "$LA_DIR"
  cat > "$PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.hrpc.edge</string>
  <key>ProgramArguments</key><array><string>$BIN_DIR/hrpc-edge</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
</dict>
</plist>
EOF
  launchctl unload "$PLIST" 2>/dev/null || true
  launchctl load -w "$PLIST" || true
  echo "==> Installed & started LaunchAgent: com.hrpc.edge"
fi

# Wait briefly for health endpoint
READY=0
i=0
while [ "$i" -lt 20 ]; do
  if curl -fsS --max-time 2 http://127.0.0.1:7472/edge/v1/status >/dev/null 2>&1; then
    READY=1
    break
  fi
  sleep 0.5
  i=$((i + 1))
done

echo ""
if [ "$READY" -eq 1 ]; then
  echo "HRPC is running!"
else
  echo "HRPC binaries installed (start with: $BIN_DIR/hrpc-edge)"
fi
echo "  Guided Setup : http://127.0.0.1:7472/welcome"
echo "  Fleet Hub    : http://127.0.0.1:7472/"
echo "  HTTPS Serve  : tailscale serve --bg --https=443 http://127.0.0.1:7472"
echo "  (On Linux, allow non-sudo serve once: sudo tailscale set --operator=\$USER)"
