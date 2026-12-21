//! Data types for the Aether network subsystem.
//!
//! These structs and enums are the core domain models that flow
//! between the Rust backend and the React frontend via Tauri IPC.

use serde::{Deserialize, Serialize};

/// The operating mode of a wireless network interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InterfaceMode {
    /// Standard client mode — connects to access points.
    Managed,
    /// Raw packet capture mode — sniffs all 802.11 frames.
    Monitor,
    /// Mode could not be determined.
    Unknown,
}

impl InterfaceMode {
    /// Parse a mode string (from `iw` or `iwconfig` output) into an enum variant.
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "managed" => InterfaceMode::Managed,
            "monitor" => InterfaceMode::Monitor,
            // `iw` reports "managed" but `iwconfig` uses "Mode:Managed"
            "mode:managed" => InterfaceMode::Managed,
            "mode:monitor" => InterfaceMode::Monitor,
            _ => InterfaceMode::Unknown,
        }
    }

    /// Returns the `iw` type string used in `iw <iface> set type <mode>`.
    pub fn as_iw_type(&self) -> &'static str {
        match self {
            InterfaceMode::Managed => "managed",
            InterfaceMode::Monitor => "monitor",
            InterfaceMode::Unknown => "managed", // default fallback
        }
    }

    /// The opposite mode — used for toggle operations.
    pub fn toggled(&self) -> Self {
        match self {
            InterfaceMode::Managed => InterfaceMode::Monitor,
            InterfaceMode::Monitor => InterfaceMode::Managed,
            InterfaceMode::Unknown => InterfaceMode::Monitor,
        }
    }
}

impl std::fmt::Display for InterfaceMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InterfaceMode::Managed => write!(f, "Managed"),
            InterfaceMode::Monitor => write!(f, "Monitor"),
            InterfaceMode::Unknown => write!(f, "Unknown"),
        }
    }
}

/// Represents a single network interface discovered on the system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkInterface {
    /// Interface name (e.g. "wlan0", "wlp3s0").
    pub name: String,

    /// Hardware MAC address (e.g. "aa:bb:cc:dd:ee:ff").
    pub mac_address: Option<String>,

    /// Current operating mode.
    pub mode: InterfaceMode,

    /// Whether the interface is currently UP.
    pub is_up: bool,

    /// Whether this is a wireless interface.
    pub is_wireless: bool,

    /// Kernel driver in use (e.g. "ath9k", "rtl8812au").
    pub driver: Option<String>,

    /// Chipset / device description.
    pub chipset: Option<String>,

    /// PHY index from `iw dev` (e.g. "phy0").
    pub phy: Option<String>,
}

/// Result of a mode toggle operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterfaceModeResult {
    /// The interface that was modified.
    pub interface_name: String,

    /// The mode before the toggle.
    pub previous_mode: InterfaceMode,

    /// The mode after the toggle.
    pub current_mode: InterfaceMode,

    /// Whether the operation succeeded.
    pub success: bool,

    /// Human-readable status message.
    pub message: String,
}

// ─────────────────────────────────────────────────
// Packet Capture Types
// ─────────────────────────────────────────────────

/// A parsed 802.11 Beacon / Probe Response frame enriched with IE metadata
/// and live raw-packet traffic statistics observed for the BSSID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeaconFrame {
    /// BSSID of the access point (MAC address, e.g. "AA:BB:CC:DD:EE:FF").
    pub bssid: String,

    /// Network name. Empty string for hidden networks.
    pub ssid: String,

    /// Primary WiFi channel number (1–14 for 2.4 GHz, 36–177 for 5 GHz, 1–233 for 6 GHz).
    pub channel: u8,

    /// Received Signal Strength Indicator in dBm (e.g. −45).
    /// Typical range: −100 (weak) to −20 (very strong).
    pub rssi: i8,

    /// Primary frequency in MHz (e.g. 2437 for channel 6).
    pub frequency_mhz: u16,

    /// Unix timestamp (milliseconds) when this frame was captured.
    pub timestamp_ms: u64,

    /// Detected security suite ("Open", "WEP", "WPA", "WPA2", "WPA2/WPA3", "WPA3", "WPA2-Ent", "WPA3-Ent").
    #[serde(default)]
    pub security: String,

    /// Channel bandwidth in MHz (20, 40, 80, or 160).
    #[serde(default = "default_channel_width")]
    pub channel_width_mhz: u16,

    /// Center channel for bonded 40/80/160 MHz channels (defaults to primary channel).
    #[serde(default)]
    pub center_channel: u8,

    /// Detected 802.11 generation ("Wi-Fi 7", "Wi-Fi 6", "Wi-Fi 5", "Wi-Fi 4", "802.11a/g").
    #[serde(default)]
    pub wifi_standard: String,

    /// Antenna noise floor in dBm from Radiotap, if reported by the adapter.
    #[serde(default)]
    pub noise_dbm: Option<i8>,

    /// Beacon interval in milliseconds (converted from 802.11 TUs).
    #[serde(default)]
    pub beacon_interval_ms: u16,

    /// Cumulative raw 802.11 data frames observed for this BSSID in the current capture session.
    #[serde(default)]
    pub data_frames: u64,

    /// Cumulative raw bytes observed for this BSSID in the current capture session.
    #[serde(default)]
    pub total_bytes: u64,

    /// Number of unique unicast client station MACs observed communicating with this BSSID.
    #[serde(default)]
    pub client_count: u32,

    /// Recently active client MAC addresses observed on this BSSID (capped to top 16).
    #[serde(default)]
    pub clients: Vec<String>,

    /// True when the beacon/probe response carries a WPS Information Element
    /// (vendor IE 00:50:F2:04) — drives automatic WPS attack selection.
    #[serde(default)]
    pub wps: bool,
}

fn default_channel_width() -> u16 {
    20
}

/// Aggregated raw 802.11 RF energy & packet volume observed on a single frequency
/// during one 250ms sweep window. Drives the simulated RF spectrum trace & waterfall.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpectrumBin {
    pub frequency_mhz: u16,
    pub channel: u8,
    pub peak_dbm: i8,
    pub avg_dbm: i8,
    pub noise_dbm: Option<i8>,
    pub packet_count: u32,
    pub mgmt_count: u32,
    pub data_count: u32,
    pub ctrl_count: u32,
    pub bytes: u64,
}

/// Status payload returned by start/stop capture commands.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureStatus {
    /// The interface being captured on.
    pub interface_name: String,

    /// Whether a capture is currently active.
    pub active: bool,

    /// Human-readable message.
    pub message: String,

    /// Locked channel (if any), or None for Auto-Hop.
    #[serde(default)]
    pub channel_lock: Option<u16>,

    /// Current channel the hopper/radio is tuned to (0 if unknown).
    #[serde(default)]
    pub current_channel: u16,
}

/// Batched telemetry event emitted to the frontend every ~250ms.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeaconBatch {
    /// Deduplicated latest beacon per BSSID received (or updated with traffic) in this window.
    pub latest: Vec<BeaconFrame>,

    /// Bounded chronological beacon samples for time-series views (Hunt mode).
    pub samples: Vec<BeaconFrame>,

    /// Total beacon/probe-response frames parsed during this batch window.
    pub frame_count: u64,

    /// Total raw 802.11 frames (management + control + data) captured in this window.
    #[serde(default)]
    pub raw_packet_count: u64,

    /// Total raw bytes captured across all 802.11 frames in this window.
    #[serde(default)]
    pub raw_bytes: u64,

    /// Per-frequency RF power & raw traffic bins for the live spectrum trace & waterfall.
    #[serde(default)]
    pub spectrum_bins: Vec<SpectrumBin>,

    /// Duration of this batch window in milliseconds.
    pub window_ms: u64,

    /// Channel currently tuned by the hopper/lock (0 if unknown).
    pub current_channel: u16,

    /// Active channel lock, or None when auto-hopping.
    pub channel_lock: Option<u16>,
}

/// Event payload emitted when a capture stops (either cleanly or due to an error).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureStoppedEvent {
    pub interface_name: String,
    pub reason: String,
    pub error: Option<String>,
}

/// Availability of standard Linux wireless CLI tools + external audit/crack tools.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ToolAvailability {
    pub iw: bool,
    pub ip: bool,
    pub airmon_ng: bool,
    pub nmcli: bool,
    #[serde(default)]
    pub hcxdumptool: bool,
    #[serde(default)]
    pub hcxpcapngtool: bool,
    #[serde(default)]
    pub bettercap: bool,
    #[serde(default)]
    pub hashcat: bool,
    /// Wifite-style WEP/WPS/WPA external tooling.
    #[serde(default)]
    pub airodump_ng: bool,
    #[serde(default)]
    pub aireplay_ng: bool,
    #[serde(default)]
    pub aircrack_ng: bool,
    #[serde(default)]
    pub packetforge_ng: bool,
    #[serde(default)]
    pub reaver: bool,
    #[serde(default)]
    pub bully: bool,
    #[serde(default)]
    pub wash: bool,
    #[serde(default)]
    pub tshark: bool,
    #[serde(default)]
    pub cowpatty: bool,
    #[serde(default)]
    pub hcxdumptool_version: Option<String>,
    #[serde(default)]
    pub hcxpcapngtool_version: Option<String>,
    #[serde(default)]
    pub bettercap_version: Option<String>,
    #[serde(default)]
    pub hashcat_version: Option<String>,
}

/// Host runtime environment details for diagnostics & smart defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentInfo {
    pub is_wsl: bool,
    pub is_root: bool,
    pub kernel_release: String,
    pub default_interface: Option<String>,
    pub tools: ToolAvailability,
}

/// Metadata for a saved handshake `.pcap`/`.pcapng` capture file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedPcapInfo {
    pub filename: String,
    pub path: String,
    pub bssid: Option<String>,
    pub size_bytes: u64,
    pub modified_ms: u64,
    /// Sibling hashcat mode-22000 hash file if one has been extracted.
    #[serde(default)]
    pub hash_file: Option<String>,
    /// Sibling `.cracked.txt` results file if hashcat has produced results.
    #[serde(default)]
    pub cracked_file: Option<String>,
}
