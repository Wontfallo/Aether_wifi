#!/usr/bin/env bash
# ═══════════════════════════════════════════════════════
#  AETHER WiFi Auditor — One-Command Launcher
# ═══════════════════════════════════════════════════════
#
#  Usage:
#    bash ./aether.sh            # Web Mode (default)
#    bash ./aether.sh --web      # Web Mode (explicit)
#    bash ./aether.sh --tauri    # Legacy Tauri desktop dev launcher
#    bash ./aether.sh --help     # Show usage and environment variables
#
#  Optional overrides:
#    AETHER_IFACE=wlan1 bash ./aether.sh
#    AETHER_HOST=127.0.0.1 AETHER_PORT=1421 bash ./aether.sh
#    AETHER_REG_DOMAIN=US AETHER_TXPOWER=auto bash ./aether.sh
#    AETHER_REBUILD=1 bash ./aether.sh
#    AETHER_RESTORE_MANAGED=0 bash ./aether.sh
#    AETHER_GLOBAL_NETWORK_KILL=1 bash ./aether.sh
#
# ═══════════════════════════════════════════════════════

set -euo pipefail

MODE="web"

print_usage() {
    cat <<'EOF'
AETHER WiFi Auditor — One-Command Launcher

Usage:
  bash ./aether.sh            Launch Aether in Web Mode (default)
  bash ./aether.sh --web      Launch Aether in Web Mode (standalone Axum server)
  bash ./aether.sh --tauri    Launch legacy Tauri desktop app (dev mode)
  bash ./aether.sh -h|--help  Show this help message

Environment variables:
  AETHER_IFACE                 Wireless interface to use (default: wlan0)
  AETHER_HOST                  Bind address for Web Mode (default: 127.0.0.1)
  AETHER_PORT                  Port for Web Mode (default: 1421)
  AETHER_REG_DOMAIN            2-letter regulatory domain (default: US; 'none' to skip)
  AETHER_TXPOWER               Radio TX power: 'auto', integer dBm (e.g. 25, 30), or 'none' (default: auto)
  AETHER_REBUILD               Set to 1 to force rebuilding frontend dist/ in Web Mode
  AETHER_RESTORE_MANAGED       Restore interface to managed mode on exit (default: 1)
  AETHER_GLOBAL_NETWORK_KILL   Allow global network-manager kill operations (default: unset)
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --web)
            MODE="web"
            shift
            ;;
        --tauri)
            MODE="tauri"
            shift
            ;;
        -h|--help)
            print_usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            echo "" >&2
            print_usage >&2
            exit 2
            ;;
    esac
done

IFACE="${AETHER_IFACE:-wlan0}"
HOST="${AETHER_HOST:-127.0.0.1}"
PORT="${AETHER_PORT:-1421}"
REG_DOMAIN="${AETHER_REG_DOMAIN:-US}"
TXPOWER="${AETHER_TXPOWER:-auto}"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="${AETHER_PROJECT_DIR:-$SCRIPT_DIR}"
RESTORE_MANAGED="${AETHER_RESTORE_MANAGED:-1}"
NEEDS_CLEANUP=0
NETWORKMANAGER_WAS_ACTIVE=0
WPASUPPLICANT_WAS_ACTIVE=0

RED='\033[0;31m'
GREEN='\033[0;32m'
CYAN='\033[0;36m'
YELLOW='\033[1;33m'
NC='\033[0m'

service_is_active() {
    local service="$1"
    command -v systemctl &>/dev/null && systemctl is-active --quiet "$service"
}

restore_interface_state() {
    if [ "$RESTORE_MANAGED" != "1" ] || [ "$NEEDS_CLEANUP" -ne 1 ]; then
        return
    fi
    NEEDS_CLEANUP=0

    echo -e ""
    echo -e "${YELLOW}[cleanup]${NC} Restoring ${IFACE} to managed mode..."

    sudo ip link set "$IFACE" down &>/dev/null || true
    sudo iw "$IFACE" set type managed &>/dev/null || true
    sudo ip link set "$IFACE" up &>/dev/null || true

    if command -v nmcli &>/dev/null; then
        sudo nmcli device set "$IFACE" managed yes &>/dev/null || true
    fi

    if command -v systemctl &>/dev/null; then
        if [ "$NETWORKMANAGER_WAS_ACTIVE" -eq 1 ]; then
            sudo systemctl restart NetworkManager &>/dev/null || true
        fi

        if [ "$WPASUPPLICANT_WAS_ACTIVE" -eq 1 ]; then
            sudo systemctl restart wpa_supplicant &>/dev/null || true
        fi
    fi

    echo -e "  ${GREEN}✓${NC} ${IFACE} restored to managed mode"
}

trap restore_interface_state EXIT INT TERM

if [ "$MODE" = "web" ] && [ "$(id -u)" -eq 0 ]; then
    echo -e "${RED}[ERROR] Do not run aether.sh as root in Web Mode.${NC}"
    echo "  Run as your normal unprivileged user: bash ./aether.sh"
    echo "  The launcher builds frontend/Rust as your user and uses sudo -E only for aether-web."
    exit 1
fi

echo -e "${CYAN}"
echo "  ╔══════════════════════════════════════╗"
echo "  ║        ◈ AETHER WiFi Auditor ◈       ║"
if [ "$MODE" = "web" ]; then
    echo "  ║       Launching Web Mode...          ║"
else
    echo "  ║     Launching Legacy Tauri Mode...   ║"
fi
echo "  ╚══════════════════════════════════════╝"
echo -e "${NC}"

# ── 1. Source Rust toolchain ──
# When invoked via sudo (legacy mode), $HOME is root's home; fall back to the invoking user's.
TOOLCHAIN_HOME="$HOME"
if [ "$(id -u)" -eq 0 ] && [ -n "${SUDO_USER:-}" ]; then
    TOOLCHAIN_HOME="$(getent passwd "$SUDO_USER" | cut -d: -f6)"
fi
if [ -f "$TOOLCHAIN_HOME/.cargo/env" ]; then
    source "$TOOLCHAIN_HOME/.cargo/env"
fi
case ":$PATH:" in
    *":$TOOLCHAIN_HOME/.cargo/bin:"*) ;;
    *) [ -d "$TOOLCHAIN_HOME/.cargo/bin" ] && export PATH="$TOOLCHAIN_HOME/.cargo/bin:$PATH" ;;
esac

if ! command -v cargo &>/dev/null; then
    echo -e "${RED}[ERROR] cargo not found. Install Rust first:${NC}"
    echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
    exit 1
fi

if service_is_active NetworkManager; then
    NETWORKMANAGER_WAS_ACTIVE=1
fi

if service_is_active wpa_supplicant; then
    WPASUPPLICANT_WAS_ACTIVE=1
fi

TOTAL_STEPS=5
if [ "$MODE" = "tauri" ]; then
    TOTAL_STEPS=3
fi

# ── 2. Check WiFi adapter ──
echo -e "${YELLOW}[1/${TOTAL_STEPS}]${NC} Checking WiFi adapter (${IFACE})..."
if ! ip link show "$IFACE" &>/dev/null; then
    if command -v airmon-ng &>/dev/null && ip link show "${IFACE}mon" &>/dev/null; then
        echo -e "  Found leftover monitor interface ${IFACE}mon, attempting recovery..."
        sudo airmon-ng stop "${IFACE}mon" &>/dev/null || true
    fi

    if ! ip link show "$IFACE" &>/dev/null; then
        echo -e "${RED}[ERROR] Interface '$IFACE' not found.${NC}"
        echo "  Available interfaces:"
        ip link show | grep -E "^[0-9]+" | awk '{print "    " $2}'
        echo ""
        echo "  Set a different interface: AETHER_IFACE=wlanX bash ./aether.sh"
        exit 1
    fi
fi
echo -e "  ${GREEN}✓${NC} Found $IFACE"
NEEDS_CLEANUP=1

# ── 3. Set monitor mode if needed ──
echo -e "${YELLOW}[2/${TOTAL_STEPS}]${NC} Ensuring monitor mode..."
CURRENT_MODE=$(iw dev "$IFACE" info 2>/dev/null | grep type | awk '{print $2}')
if [ "$CURRENT_MODE" = "monitor" ]; then
    echo -e "  ${GREEN}✓${NC} Already in monitor mode"
else
    echo -e "  Setting $IFACE to monitor mode (requires sudo)..."
    sudo ip link set "$IFACE" down
    sudo iw "$IFACE" set type monitor
    sudo ip link set "$IFACE" up
    echo -e "  ${GREEN}✓${NC} Monitor mode activated"
fi

# Preserve the existing radio channel selection.
echo "Keeping current channel selection"

# ── 3b. Configure regulatory domain & radio TX power ──
if [ -n "$REG_DOMAIN" ] && [ "${REG_DOMAIN,,}" != "none" ]; then
    REG_UPPER="${REG_DOMAIN^^}"
    if [[ "$REG_UPPER" =~ ^[A-Z]{2}$ ]]; then
        if sudo iw reg set "$REG_UPPER" 2>/dev/null; then
            echo -e "  ${GREEN}✓${NC} Regulatory domain set to ${REG_UPPER}"
        else
            echo -e "  ${YELLOW}!${NC} Could not set regulatory domain to ${REG_UPPER} (continuing)"
        fi
    else
        echo -e "${RED}[ERROR] Invalid AETHER_REG_DOMAIN '${REG_DOMAIN}'. Use a 2-letter code (e.g. US) or 'none'.${NC}" >&2
        exit 2
    fi
fi

if [ -n "$TXPOWER" ] && [ "${TXPOWER,,}" != "none" ]; then
    TX_LOWER="${TXPOWER,,}"
    if [ "$TX_LOWER" = "auto" ]; then
        if sudo iw dev "$IFACE" set txpower auto 2>/dev/null; then
            echo -e "  ${GREEN}✓${NC} TX power mode set to auto"
        else
            echo -e "  ${YELLOW}!${NC} Driver ignored 'set txpower auto' (continuing)"
        fi
    elif [[ "$TXPOWER" =~ ^[0-9]+$ ]] && [ "$TXPOWER" -ge 1 ] && [ "$TXPOWER" -le 30 ]; then
        TX_MBM=$((TXPOWER * 100))
        if sudo iw dev "$IFACE" set txpower fixed "$TX_MBM" 2>/dev/null; then
            echo -e "  ${GREEN}✓${NC} TX power set to ${TXPOWER} dBm (${TX_MBM} mBm)"
        else
            echo -e "  ${YELLOW}!${NC} Driver rejected fixed TX power ${TXPOWER} dBm (falling back to driver default)"
        fi
    else
        echo -e "${RED}[ERROR] Invalid AETHER_TXPOWER '${TXPOWER}'. Use 'auto', integer dBm 1-30 (e.g. 25, 30), or 'none'.${NC}" >&2
        exit 2
    fi
fi

LIVE_TXPOWER="$(iw dev "$IFACE" info 2>/dev/null | awk '/txpower/ {print $2 " " $3; exit}')"
LIVE_REG="$(iw reg get 2>/dev/null | awk '/^country / {sub(/:$/, "", $2); print $2; exit}')"
RADIO_SUMMARY="${LIVE_TXPOWER:-unknown} (reg: ${LIVE_REG:-unknown})"
echo -e "  ${GREEN}✓${NC} Live radio TX power: ${RADIO_SUMMARY}"

cd "$PROJECT_DIR"

if [ "$MODE" = "web" ]; then
    # ── 4. Build frontend if missing, forced, or stale (as normal unprivileged user) ──
    echo -e "${YELLOW}[3/${TOTAL_STEPS}]${NC} Checking frontend bundle (dist/)..."
    NEEDS_FRONTEND_BUILD=0
    if [ "${AETHER_REBUILD:-0}" = "1" ]; then
        echo -e "  AETHER_REBUILD=1 set; rebuilding frontend..."
        NEEDS_FRONTEND_BUILD=1
    elif [ ! -f "$PROJECT_DIR/dist/index.html" ]; then
        echo -e "  dist/index.html missing; building frontend..."
        NEEDS_FRONTEND_BUILD=1
    elif [ -d "$PROJECT_DIR/src" ] && [ -n "$(find "$PROJECT_DIR/src" -type f -newer "$PROJECT_DIR/dist/index.html" -print -quit)" ]; then
        echo -e "  Source files in src/ changed since last build; rebuilding frontend..."
        NEEDS_FRONTEND_BUILD=1
    fi

    if [ "$NEEDS_FRONTEND_BUILD" -eq 1 ]; then
        if ! command -v npm &>/dev/null; then
            echo -e "${RED}[ERROR] npm not found. Install Node.js/npm to build the frontend.${NC}"
            exit 1
        fi
        npm run build
        echo -e "  ${GREEN}✓${NC} Frontend built"
    else
        echo -e "  ${GREEN}✓${NC} Frontend dist/ is up to date (set AETHER_REBUILD=1 to force)"
    fi

    # ── 5. Build aether-web binary as normal unprivileged user ──
    echo -e "${YELLOW}[4/${TOTAL_STEPS}]${NC} Building aether-web binary (unprivileged)..."
    cargo build --manifest-path src-tauri/Cargo.toml --bin aether-web
    echo -e "  ${GREEN}✓${NC} Built ./src-tauri/target/debug/aether-web"

    # ── 6. Launch ONLY the compiled aether-web binary with sudo -E ──
    echo -e "${YELLOW}[5/${TOTAL_STEPS}]${NC} Launching Aether Web Server..."
    echo -e ""
    echo -e "  ${GREEN}══════════════════════════════════════════════════════════${NC}"
    echo -e "  ${GREEN}  Aether Web UI: http://localhost:${PORT}${NC}"
    echo -e "  ${GREEN}  Bind address:  http://${HOST}:${PORT}${NC}"
    echo -e "  ${GREEN}  Interface:     ${IFACE} (Monitor Mode)${NC}"
    echo -e "  ${GREEN}  Radio TX:      ${RADIO_SUMMARY}${NC}"
    echo -e "  ${GREEN}  WSL2 tip:      Windows users can open the URL above${NC}"
    echo -e "  ${GREEN}                 straight in their Windows browser.${NC}"
    echo -e "  ${GREEN}  Press Ctrl+C to stop and restore ${IFACE}.${NC}"
    echo -e "  ${GREEN}══════════════════════════════════════════════════════════${NC}"
    echo ""

    AETHER_IFACE="$IFACE" \
        AETHER_HOST="$HOST" \
        AETHER_PORT="$PORT" \
        sudo -E ./src-tauri/target/debug/aether-web
else
    # ── Legacy Tauri Mode: Allow X11 access for root & launch ──
    echo -e "${YELLOW}[3/${TOTAL_STEPS}]${NC} Launching Aether (Legacy Tauri Mode)..."
    if command -v xhost &>/dev/null && [ -n "${DISPLAY:-}" ]; then
        xhost +local:root &>/dev/null 2>&1 || true
    fi

    echo -e ""
    echo -e "  ${GREEN}══════════════════════════════════════${NC}"
    echo -e "  ${GREEN}  Aether is starting...               ${NC}"
    echo -e "  ${GREEN}  Interface: $IFACE (Monitor Mode)     ${NC}"
    echo -e "  ${GREEN}  Close the window to stop.            ${NC}"
    echo -e "  ${GREEN}══════════════════════════════════════${NC}"
    echo ""

    # Launch Tauri dev (with sudo for pcap access)
    # When the GTK app runs as root, its glycin SVG loader sandbox (bwrap) runs
    # with only uid 0 mapped, so it cannot traverse /home/<user> (mode 700) to
    # reach ~/.cache/glycin. Point its cache at a world-accessible directory.
    AETHER_CACHE_DIR="${AETHER_CACHE_DIR:-/tmp/aether-cache}"
    mkdir -p "$AETHER_CACHE_DIR"
    chmod 1777 "$AETHER_CACHE_DIR" 2>/dev/null || true

    AETHER_IFACE="$IFACE" \
        WEBKIT_DISABLE_DMABUF_RENDERER=1 \
        WEBKIT_DISABLE_COMPOSITING_MODE=1 \
        XDG_CACHE_HOME="$AETHER_CACHE_DIR" \
        sudo -E "$(command -v cargo)" tauri dev 2>&1
fi
