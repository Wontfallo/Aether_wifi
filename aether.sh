#!/usr/bin/env bash
# ═══════════════════════════════════════════════════════
#  AETHER WiFi Auditor — One-Command Launcher
# ═══════════════════════════════════════════════════════
#
#  Usage:
#    bash ./aether.sh
#
#  Optional overrides:
#    AETHER_IFACE=wlan1 bash ./aether.sh
#    AETHER_RESTORE_MANAGED=0 bash ./aether.sh
#
# ═══════════════════════════════════════════════════════

set -euo pipefail

IFACE="${AETHER_IFACE:-wlan0}"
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

echo -e "${CYAN}"
echo "  ╔══════════════════════════════════════╗"
echo "  ║        ◈ AETHER WiFi Auditor ◈       ║"
echo "  ║          Launching System...          ║"
echo "  ╚══════════════════════════════════════╝"
echo -e "${NC}"

# ── 1. Source Rust toolchain ──
# When invoked via sudo, $HOME is root's home; fall back to the invoking user's.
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

# ── 2. Check WiFi adapter ──
echo -e "${YELLOW}[1/4]${NC} Checking WiFi adapter (${IFACE})..."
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
echo -e "${YELLOW}[2/4]${NC} Ensuring monitor mode..."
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

# ── 5. Allow X11 access for root & launch ──
echo -e "${YELLOW}[4/4]${NC} Launching Aether..."
if command -v xhost &>/dev/null && [ -n "${DISPLAY:-}" ]; then
    xhost +local:root &>/dev/null 2>&1 || true
fi

cd "$PROJECT_DIR"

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
    sudo -E "$(which cargo)" tauri dev 2>&1
