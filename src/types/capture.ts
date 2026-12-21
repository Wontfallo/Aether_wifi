/**
 * Aether — Packet Capture & System Types
 *
 * TypeScript interfaces mirroring the Rust backend structs in `src-tauri`.
 */

export interface BeaconFrame {
    /** BSSID of the access point (MAC address, e.g. "AA:BB:CC:DD:EE:FF") */
    bssid: string;
    /** Network name (SSID). Empty string for hidden networks. */
    ssid: string;
    /** Primary WiFi channel number (1–14 for 2.4 GHz, 36–177 for 5 GHz, 1–233 for 6 GHz) */
    channel: number;
    /** Received Signal Strength Indicator in dBm (e.g. -45). Range: -100 to -20 */
    rssi: number;
    /** Primary frequency in MHz (e.g. 2437 for channel 6) */
    frequency_mhz: number;
    /** Unix timestamp in milliseconds when this frame was captured */
    timestamp_ms: number;
    /** Security suite ("Open", "WEP", "WPA", "WPA2", "WPA2/WPA3", "WPA3", "WPA2-Ent") */
    security?: string;
    /** Channel bandwidth in MHz (20, 40, 80, 160) */
    channel_width_mhz?: number;
    /** Center channel for bonded 40/80/160 MHz channels */
    center_channel?: number;
    /** Wi-Fi generation ("Wi-Fi 7", "Wi-Fi 6", "Wi-Fi 5", "Wi-Fi 4", "802.11a/g") */
    wifi_standard?: string;
    /** Radiotap antenna noise floor in dBm, if reported */
    noise_dbm?: number | null;
    /** Beacon interval in milliseconds */
    beacon_interval_ms?: number;
    /** Cumulative raw 802.11 data frames seen for this BSSID */
    data_frames?: number;
    /** Cumulative raw bytes seen for this BSSID */
    total_bytes?: number;
    /** Unique unicast client stations observed talking to this BSSID */
    client_count?: number;
    /** Recently active client station MACs */
    clients?: string[];
    /** True when the beacon carries a WPS Information Element (00:50:F2:04) */
    wps?: boolean;
}

export interface SpectrumBin {
    frequency_mhz: number;
    channel: number;
    peak_dbm: number;
    avg_dbm: number;
    noise_dbm: number | null;
    packet_count: number;
    mgmt_count: number;
    data_count: number;
    ctrl_count: number;
    bytes: number;
}

export interface BeaconBatch {
    latest: BeaconFrame[];
    samples: BeaconFrame[];
    frame_count: number;
    raw_packet_count?: number;
    raw_bytes?: number;
    spectrum_bins?: SpectrumBin[];
    window_ms: number;
    current_channel: number;
    channel_lock: number | null;
}

export interface CaptureStoppedEvent {
    interface_name: string;
    reason: string;
    error: string | null;
}

export interface CaptureStatus {
    interface_name: string;
    active: boolean;
    message: string;
    channel_lock?: number | null;
    current_channel?: number;
}

export interface AetherError {
    code: string;
    message: string;
}

export interface DeauthResult {
    success: boolean;
    message: string;
    bssid: string;
    packets_sent: number;
}

export type AuditEngine = "auto" | "hcxdumptool" | "native" | "bettercap";

export interface HandshakeResult {
    success: boolean;
    message: string;
    pcap_path: string | null;
    /** Concrete engine handling the capture (`native`, `hcxdumptool`, `bettercap`) */
    engine?: string | null;
    /** Sidecar hashcat mode-22000 hash file path, when available */
    hash_file?: string | null;
}

export interface CaptureOperationStatus {
    phase: string;
    message: string;
    progress: number;
    bssid?: string | null;
    pcap_path?: string | null;
    /** Current deauth/listen attempt number (0 for passive listening) */
    attempt?: number | null;
    /** 4-way handshake messages observed so far (1..4 => M1..M4) */
    messages_seen?: number[];
    /** Number of matching EAPOL frames captured so far */
    eapol_frames?: number | null;
    /** Client station MAC addresses learned for the target BSSID */
    clients?: string[];
    /** PMKID captured from EAPOL-Key M1 (hex), if present */
    pmkid?: string | null;
    /** Concrete engine handling this session (`native`, `hcxdumptool`, `bettercap`) */
    engine?: string | null;
    /** Sidecar hashcat mode-22000 hash file path, when available */
    hash_file?: string | null;
}

export interface NetworkInterface {
    name: string;
    mac_address: string | null;
    mode: "managed" | "monitor" | "unknown";
    is_up: boolean;
    is_wireless: boolean;
    driver: string | null;
    chipset: string | null;
    phy: string | null;
}

export interface InterfaceModeResult {
    interface_name: string;
    previous_mode: string;
    current_mode: string;
    success: boolean;
    message: string;
}

export interface ToolAvailability {
    iw: boolean;
    ip: boolean;
    airmon_ng: boolean;
    nmcli: boolean;
    hcxdumptool?: boolean;
    hcxpcapngtool?: boolean;
    bettercap?: boolean;
    hashcat?: boolean;
    airodump_ng?: boolean;
    aireplay_ng?: boolean;
    aircrack_ng?: boolean;
    packetforge_ng?: boolean;
    reaver?: boolean;
    bully?: boolean;
    wash?: boolean;
    tshark?: boolean;
    cowpatty?: boolean;
    hcxdumptool_version?: string | null;
    hcxpcapngtool_version?: string | null;
    bettercap_version?: string | null;
    hashcat_version?: string | null;
}

export interface EnvironmentInfo {
    is_wsl: boolean;
    is_root: boolean;
    kernel_release: string;
    default_interface: string | null;
    tools: ToolAvailability;
}

export interface CapturedPcapInfo {
    filename: string;
    path: string;
    bssid: string | null;
    size_bytes: number;
    modified_ms: number;
    /** Sibling hashcat mode-22000 hash file if one has been extracted */
    hash_file?: string | null;
    /** Sibling `.cracked.txt` results file if hashcat produced results */
    cracked_file?: string | null;
}

// ─────────────────────────────────────────────────
// Loot Chest / hashcat post-processing
// ─────────────────────────────────────────────────

export interface CrackDevice {
    name: string;
    vendor?: string | null;
    /** "GPU", "CPU", etc. */
    kind: string;
    is_gpu: boolean;
    memory_mb?: number | null;
}

export interface WordlistOption {
    label: string;
    path: string;
    size_bytes?: number | null;
}

export interface RuleOption {
    label: string;
    path: string;
    size_bytes?: number | null;
}

export type HashcatAttackMode =
    | "wordlist"
    | "mask"
    | "hybrid_wordlist_mask"
    | "hybrid_mask_wordlist";

export interface HashcatCrackOptions {
    attackMode: HashcatAttackMode;
    ruleFile?: string | null;
    mask?: string | null;
    customCharset1?: string | null;
    increment?: boolean;
    incrementMin?: number | null;
    incrementMax?: number | null;
}

export interface CrackEnvironment {
    hashcat_installed: boolean;
    hashcat_version?: string | null;
    hcxpcapngtool_installed: boolean;
    devices: CrackDevice[];
    wordlists: WordlistOption[];
    rules?: RuleOption[];
    has_gpu: boolean;
    /** Directory providing NVIDIA NVRTC (`libnvrtc.so`) to hashcat CUDA, if found. */
    nvrtc_lib_dir?: string | null;
    /** Actionable diagnostic when hashcat runs without a GPU backend. */
    gpu_hint?: string | null;
}

export interface CrackedEntry {
    hash: string;
    plaintext: string;
}

export interface WpaHashLine {
    raw: string;
    hash_type: string;
    /** "handshake" or "pmkid" */
    kind: string;
    value: string;
    bssid?: string | null;
    bssid_hex?: string | null;
    station?: string | null;
    station_hex?: string | null;
    essid_hex: string;
    essid: string;
    pmkid?: string | null;
    mic?: string | null;
    message_pair?: number | null;
    messages_seen: number[];
    complete: boolean;
}

export interface HashExtractionResult {
    hash_file: string;
    hashes: WpaHashLine[];
}

export interface HashcatResult {
    success: boolean;
    message: string;
    hash_file?: string | null;
    cracked_file?: string | null;
}

export interface HashcatDeviceEvent {
    device_id: number;
    name: string;
    kind: string;
    speed_hps: number;
    temp_c?: number | null;
    util_pct?: number | null;
}

export interface HashcatStatusEvent {
    running: boolean;
    hash_file: string;
    wordlist?: string | null;
    cracked_file?: string | null;
    /** starting | running | cracked | exhausted | stopped | error */
    phase: string;
    message: string;
    progress: number;
    status_code?: number | null;
    recovered?: number | null;
    total_hashes?: number | null;
    speed_hps?: number | null;
    eta_secs?: number | null;
    time_running?: number | null;
    devices: HashcatDeviceEvent[];
    cracked: CrackedEntry[];
    error?: string | null;
}

// ─────────────────────────────────────────────────
// Wifite-style automated audit (WEP / WPA / WPS)
// ─────────────────────────────────────────────────

export type AttackMode = "auto" | "include" | "exclude";

export interface AttackDefinition {
    id: string;
    name: string;
    /** "wep" | "wpa" | "wps" */
    group: string;
    /** "WEP" | "WPA/WPA2" | "WPS" */
    protocol: string;
    description: string;
    tool: string;
    requires_client: boolean;
    default_enabled: boolean;
    order: number;
}

export interface AttackCatalog {
    attacks: AttackDefinition[];
}

/** Wifite-like include/exclude selection (sent as camelCase to Rust). */
export interface AttackSelection {
    autoSelect: boolean;
    include: string[];
    exclude: string[];
}

export interface PlannedAttack {
    id: string;
    name: string;
    group: string;
    tool: string;
}

export interface SkippedAttack {
    id: string;
    name: string;
    reason: string;
}

export interface AttackPlan {
    protocol: string;
    protocol_label: string;
    wps_advertised: boolean;
    attacks: PlannedAttack[];
    skipped: SkippedAttack[];
    summary: string;
    note: string | null;
}

export interface WepOptions {
    pps: number;
    ivThreshold: number;
    timeoutSecs: number;
    crackRestartSecs: number;
    staleRestartSecs: number;
}

export interface WpsOptions {
    tool: "auto" | "reaver" | "bully";
    pixieTimeoutSecs: number;
    ignoreLocks: boolean;
}

export interface AuditAutomationRequest {
    interface: string;
    bssid: string;
    ssid?: string | null;
    channel?: number | null;
    frequencyMhz?: number | null;
    /** Beacon security string or manual override: WEP / WPA2 / WPA3 / ... */
    security?: string | null;
    wpsAdvertised?: boolean;
    clients?: string[];
    engine?: AuditEngine;
    selection: AttackSelection;
    wep?: WepOptions;
    wps?: WpsOptions;
    deauthCount?: number | null;
    listenWindowSecs?: number | null;
    retryDelayMs?: number | null;
    maxAttempts?: number | null;
    wpaTimeoutSecs?: number | null;
}

export interface AttackResultInfo {
    attack_id: string;
    attack_name: string;
    success: boolean;
    message: string;
    key_hex?: string | null;
    key_ascii?: string | null;
    wps_pin?: string | null;
    wps_psk?: string | null;
    pcap_path?: string | null;
    hash_file?: string | null;
    ivs_path?: string | null;
    ivs_count?: number | null;
    pmkid?: string | null;
    validated?: boolean | null;
    validator?: string | null;
}

export interface AuditStatusEvent {
    phase: string;
    message: string;
    attack_id?: string | null;
    attack_name?: string | null;
    attack_index?: number | null;
    attack_total?: number | null;
    attack_progress?: number | null;
    overall_progress: number;
    success?: boolean | null;
    bssid?: string | null;
    attempt?: number | null;
    ivs?: number | null;
    clients?: string[];
    messages_seen?: number[];
    pmkid?: string | null;
    pcap_path?: string | null;
    hash_file?: string | null;
    ivs_path?: string | null;
    pin?: string | null;
    psk?: string | null;
    key_hex?: string | null;
    key_ascii?: string | null;
    result?: AttackResultInfo | null;
    results?: AttackResultInfo[];
    plan?: PlannedAttack[];
}

export interface AuditRunResult {
    success: boolean;
    message: string;
    plan: AttackPlan;
}

export interface AuditControlResult {
    success: boolean;
    message: string;
}

// ─────────────────────────────────────────────────
// Pwnagotchi mode
// ─────────────────────────────────────────────────

export interface PwnagotchiRequest {
    interface: string;
    active?: boolean;
    whitelistBssids?: string[];
    channels?: number[];
    channelDwellSecs?: number | null;
    reconTimeSecs?: number | null;
}

export interface PwnagotchiStartResult {
    success: boolean;
    message: string;
    capture_path: string;
    hash_path: string;
}

export interface PwnagotchiStatusEvent {
    running: boolean;
    /** setup | running | restarting | complete | stopped | error */
    phase: string;
    message: string;
    epoch: number;
    elapsed_secs: number;
    mode: string;
    mood: string;
    face: string;
    hashes_count: number;
    handshakes_count: number;
    pmkids_count: number;
    bssids_count: number;
    captured_bytes: number;
    whitelist_count: number;
    parts: number;
    capture_path?: string | null;
    hash_path?: string | null;
    last_pmkid?: string | null;
    last_bssid?: string | null;
    last_essid?: string | null;
    last_event?: string | null;
}

/**
 * Extract a clean human-readable message from any Tauri / JS error payload.
 */
export function formatTauriError(err: unknown): string {
    if (typeof err === "string") return err;
    if (err instanceof Error) return err.message;
    if (err && typeof err === "object") {
        const record = err as Record<string, unknown>;
        if (typeof record.message === "string") {
            return record.message;
        }
        try {
            return JSON.stringify(err);
        } catch {
            return String(err);
        }
    }
    return "An unexpected error occurred.";
}

/**
 * Detect whether a live Aether backend is available (either Tauri WebView
 * or the standalone `aether-web` Axum HTTP/WebSocket server).
 */
export function isTauriRuntime(): boolean {
    if (typeof window === "undefined") return false;
    return (
        "__TAURI_INTERNALS__" in window ||
        "__AETHER_WEB__" in window ||
        (import.meta.env as Record<string, string | undefined>).VITE_AETHER_WEB === "1"
    );
}
