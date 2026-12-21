//! Tauri IPC command handlers for offensive audit operations.
//!
//! All commands are async to keep the UI responsive. Background EAPOL sessions
//! use an RAII guard so `EapolCaptureState` is ALWAYS released when a capture
//! completes, times out, fails, or panics — preventing permanent lockups.
//!
//! Capture can run on the native Rust engine or on external proven engines
//! (`hcxdumptool` + `hcxpcapngtool`, optionally `bettercap`). Auto mode prefers
//! `hcxdumptool` when installed/version-compatible and falls back to native.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use log::{info, warn};
use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::commands::capture_commands::{self, CaptureState, PausedCapture};
use crate::error::AetherError;
use crate::runtime::EventSink;
use crate::network::audit::{
    self, CaptureProgress, DeauthInjector, HandshakeCaptureConfig, DEFAULT_DEAUTH_COUNT,
    DEFAULT_LISTEN_WINDOW_MS, DEFAULT_RETRY_DELAY_MS,
};
use crate::network::attack_suite::{
    self, AttackCatalog, AttackOutcome, AttackPlan, AttackSelection, PlannedAttack,
    TargetProtocol, WepOptions, WpsOptions,
};
use crate::network::crack;
use crate::network::external_audit::{
    self, AuditEngine, ExternalProgress, ExternalSessionConfig, ResolvedEngine,
};
use crate::network::pwnagotchi::{self, PwnagotchiConfig, PwnagotchiStatus};
use crate::network::{packet_sniffer, CaptureHandle, CapturedPcapInfo};

// ─────────────────────────────────────────────────
// Types
// ─────────────────────────────────────────────────

/// Result payload for deauth injection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeauthResult {
    pub success: bool,
    pub message: String,
    pub bssid: String,
    pub packets_sent: u32,
}

/// Result payload for handshake capture operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandshakeResult {
    pub success: bool,
    pub message: String,
    pub pcap_path: Option<String>,
    /// Engine that will execute (or executed) the capture (`native`, `hcxdumptool`, ...).
    #[serde(default)]
    pub engine: Option<String>,
    /// Sidecar hashcat mode-22000 hash file path (external engines).
    #[serde(default)]
    pub hash_file: Option<String>,
}

/// Status event emitted via `"eapol-status"` during handshake capture operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureOperationStatus {
    pub phase: String,
    pub message: String,
    pub progress: f32,
    #[serde(default)]
    pub bssid: Option<String>,
    #[serde(default)]
    pub pcap_path: Option<String>,
    /// Current deauth/listen attempt number (0 for passive listening).
    #[serde(default)]
    pub attempt: Option<u32>,
    /// 4-way handshake messages observed so far (numbers 1..=4 => M1..M4).
    #[serde(default)]
    pub messages_seen: Vec<u8>,
    /// Number of matching EAPOL frames captured so far.
    #[serde(default)]
    pub eapol_frames: Option<u32>,
    /// Client station MAC addresses learned for the target BSSID.
    #[serde(default)]
    pub clients: Vec<String>,
    /// PMKID captured from EAPOL-Key M1 (hex), if present.
    #[serde(default)]
    pub pmkid: Option<String>,
    /// Concrete engine handling this session (`native`, `hcxdumptool`, `bettercap`).
    #[serde(default)]
    pub engine: Option<String>,
    /// Sidecar hashcat mode-22000 hash file path, when available.
    #[serde(default)]
    pub hash_file: Option<String>,
}

// ─────────────────────────────────────────────────
// State: tracks active EAPOL capture with RAII cleanup
// ─────────────────────────────────────────────────

/// Managed Tauri state for the EAPOL handshake capture session.
pub struct EapolCaptureState(pub Arc<Mutex<Option<Arc<AtomicBool>>>>);

impl EapolCaptureState {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }
}

/// RAII guard that guarantees the active EAPOL slot is cleared when the worker exits.
struct EapolSessionGuard {
    state: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    token: Arc<AtomicBool>,
}

impl Drop for EapolSessionGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            let matches_current = guard
                .as_ref()
                .map(|active| Arc::ptr_eq(active, &self.token))
                .unwrap_or(false);
            if matches_current {
                *guard = None;
            }
        }
    }
}

// ─────────────────────────────────────────────────
// Wifite-style automated audit: types, state, worker & commands
// ─────────────────────────────────────────────────

/// Default per-attack time budget for WPA PMKID/handshake in automated mode so
/// the plan can move on to the next attack (wifite uses similar timeouts).
pub const DEFAULT_WPA_AUTOMATION_TIMEOUT_SECS: u64 = 120;
const PMKID_CYCLE_SECS: u64 = 8;

/// Serializable result of one attack attempt inside an automated audit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttackResultInfo {
    pub attack_id: String,
    pub attack_name: String,
    pub success: bool,
    pub message: String,
    #[serde(default)]
    pub key_hex: Option<String>,
    #[serde(default)]
    pub key_ascii: Option<String>,
    #[serde(default)]
    pub wps_pin: Option<String>,
    #[serde(default)]
    pub wps_psk: Option<String>,
    #[serde(default)]
    pub pcap_path: Option<String>,
    #[serde(default)]
    pub hash_file: Option<String>,
    #[serde(default)]
    pub ivs_path: Option<String>,
    #[serde(default)]
    pub ivs_count: Option<u32>,
    #[serde(default)]
    pub pmkid: Option<String>,
    #[serde(default)]
    pub validated: Option<bool>,
    #[serde(default)]
    pub validator: Option<String>,
}

impl From<&AttackOutcome> for AttackResultInfo {
    fn from(o: &AttackOutcome) -> Self {
        Self {
            attack_id: o.attack_id.clone(),
            attack_name: o.attack_name.clone(),
            success: o.success,
            message: o.message.clone(),
            key_hex: o.key_hex.clone(),
            key_ascii: o.key_ascii.clone(),
            wps_pin: o.wps_pin.clone(),
            wps_psk: o.wps_psk.clone(),
            pcap_path: o.pcap_path.clone(),
            hash_file: o.hash_file.clone(),
            ivs_path: o.ivs_path.clone(),
            ivs_count: o.ivs_count,
            pmkid: o.pmkid.clone(),
            validated: o.validated,
            validator: o.validator.clone(),
        }
    }
}

/// Live status emitted via `"audit-status"` during an automated audit.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuditStatusEvent {
    pub phase: String,
    pub message: String,
    #[serde(default)]
    pub attack_id: Option<String>,
    #[serde(default)]
    pub attack_name: Option<String>,
    #[serde(default)]
    pub attack_index: Option<u32>,
    #[serde(default)]
    pub attack_total: Option<u32>,
    #[serde(default)]
    pub attack_progress: Option<f32>,
    pub overall_progress: f32,
    #[serde(default)]
    pub success: Option<bool>,
    #[serde(default)]
    pub bssid: Option<String>,
    #[serde(default)]
    pub attempt: Option<u32>,
    #[serde(default)]
    pub ivs: Option<u32>,
    #[serde(default)]
    pub clients: Vec<String>,
    #[serde(default)]
    pub messages_seen: Vec<u8>,
    #[serde(default)]
    pub pmkid: Option<String>,
    #[serde(default)]
    pub pcap_path: Option<String>,
    #[serde(default)]
    pub hash_file: Option<String>,
    #[serde(default)]
    pub ivs_path: Option<String>,
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default)]
    pub psk: Option<String>,
    #[serde(default)]
    pub key_hex: Option<String>,
    #[serde(default)]
    pub key_ascii: Option<String>,
    #[serde(default)]
    pub result: Option<AttackResultInfo>,
    #[serde(default)]
    pub results: Vec<AttackResultInfo>,
    #[serde(default)]
    pub plan: Vec<attack_suite::PlannedAttack>,
}

/// Request payload for an automated wifite-style audit against one target.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditAutomationRequest {
    pub interface: String,
    pub bssid: String,
    #[serde(default)]
    pub ssid: Option<String>,
    #[serde(default)]
    pub channel: Option<u16>,
    #[serde(default)]
    pub frequency_mhz: Option<u16>,
    /// Target security string from the beacon (or manual override:
    /// `WEP`, `WPA2`, `WPA3`, ...).
    #[serde(default)]
    pub security: Option<String>,
    #[serde(default)]
    pub wps_advertised: bool,
    #[serde(default)]
    pub clients: Vec<String>,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub selection: AttackSelection,
    #[serde(default)]
    pub wep: WepOptions,
    #[serde(default)]
    pub wps: WpsOptions,
    #[serde(default)]
    pub deauth_count: Option<u32>,
    #[serde(default)]
    pub listen_window_secs: Option<u64>,
    #[serde(default)]
    pub retry_delay_ms: Option<u64>,
    #[serde(default)]
    pub max_attempts: Option<u32>,
    /// Per-attack WPA budget (PMKID/handshake) in seconds before moving on.
    #[serde(default)]
    pub wpa_timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRunResult {
    pub success: bool,
    pub message: String,
    pub plan: AttackPlan,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditControlResult {
    pub success: bool,
    pub message: String,
}

/// Request payload for Pwnagotchi-style continuous collection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PwnagotchiRequest {
    pub interface: String,
    /// `true` (default) = assoc/PMKID + deauth + passive sniff; `false` = pure
    /// passive sniffing.
    pub active: Option<bool>,
    pub whitelist_bssids: Vec<String>,
    pub channels: Vec<u16>,
    pub channel_dwell_secs: Option<u32>,
    pub recon_time_secs: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PwnagotchiStartResult {
    pub success: bool,
    pub message: String,
    pub capture_path: String,
    pub hash_path: String,
}

/// Managed Tauri state for the active automated audit session.
pub struct AuditAutomationState(pub Arc<Mutex<Option<Arc<AtomicBool>>>>);

impl AuditAutomationState {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }
}

/// Managed Tauri state for the active Pwnagotchi session.
pub struct PwnagotchiState(pub Arc<Mutex<Option<Arc<AtomicBool>>>>);

impl PwnagotchiState {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }
}

fn state_is_busy(state: &Arc<Mutex<Option<Arc<AtomicBool>>>>) -> bool {
    state.lock().map(|g| g.is_some()).unwrap_or(false)
}

fn ensure_audit_slot_free(
    automation: &Arc<Mutex<Option<Arc<AtomicBool>>>>,
    eapol: &Arc<Mutex<Option<Arc<AtomicBool>>>>,
    pwnagotchi: &Arc<Mutex<Option<Arc<AtomicBool>>>>,
) -> Result<(), AetherError> {
    if state_is_busy(automation) {
        return Err(AetherError::CaptureAlreadyRunning(
            "Automated audit (stop it first)".into(),
        ));
    }
    if state_is_busy(eapol) {
        return Err(AetherError::CaptureAlreadyRunning(
            "EAPOL capture (stop it first)".into(),
        ));
    }
    if state_is_busy(pwnagotchi) {
        return Err(AetherError::CaptureAlreadyRunning(
            "Pwnagotchi mode (stop it first)".into(),
        ));
    }
    Ok(())
}

fn emit_audit_status(app: &EventSink, status: AuditStatusEvent) {
    let _ = app.emit("audit-status", status);
}

fn overall_progress(index: u32, total: u32, attack_progress: f32) -> f32 {
    if total == 0 {
        return 0.0;
    }
    let idx = index.saturating_sub(1) as f32;
    ((idx + attack_progress.clamp(0.0, 1.0)) / total as f32).clamp(0.0, 1.0)
}

fn parse_client_hints(clients: &[String]) -> Vec<[u8; 6]> {
    clients
        .iter()
        .filter_map(|mac| match parse_mac(mac) {
            Ok(parsed) => Some(parsed),
            Err(_) => {
                warn!("Ignoring invalid client MAC hint: '{}'", mac);
                None
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn execute_pmkid_attack(
    req: &AuditAutomationRequest,
    iface: &str,
    bssid_bytes: &[u8; 6],
    bssid_hex: &str,
    planned: &PlannedAttack,
    index: u32,
    total: u32,
    stop_flag: &Arc<AtomicBool>,
    app_handle: &EventSink,
) -> AttackOutcome {
    let attack_id = attack_suite::PMKID;
    if !external_audit::command_exists("hcxdumptool")
        || !external_audit::command_exists("hcxpcapngtool")
    {
        return AttackOutcome::failure(
            attack_id,
            "PMKID capture requires hcxdumptool + hcxpcapngtool (sudo apt install hcxtools).",
        );
    }
    if !external_audit::hcxdumptool_compatible(&external_audit::hcxdumptool_info()) {
        return AttackOutcome::failure(
            attack_id,
            "PMKID capture requires hcxdumptool 7.x+ (hcxtools).",
        );
    }
    if stop_flag.load(Ordering::Relaxed) {
        return AttackOutcome::failure(attack_id, "PMKID capture stopped.");
    }

    let dir = resolve_captures_dir();
    let _ = std::fs::create_dir_all(&dir);
    let ts = timestamp_secs();
    let pcap_path = dir
        .join(format!(
            "aether_pmkid_{}_{}.pcapng",
            audit::format_mac_hex(bssid_bytes),
            ts
        ))
        .to_string_lossy()
        .to_string();
    let hash_path = crack::hash_file_for_capture(&pcap_path);
    let bssid_display = audit::format_mac(bssid_bytes);
    let wpa_timeout_secs = req
        .wpa_timeout_secs
        .unwrap_or(DEFAULT_WPA_AUTOMATION_TIMEOUT_SECS)
        .clamp(10, 3600);
    let pmkid_cycles = ((wpa_timeout_secs.min(32) / PMKID_CYCLE_SECS).max(1)) as u32;

    let mut handover = external_audit::prepare_interface_for_external(iface);
    let mut cfg = ExternalSessionConfig::new(
        ResolvedEngine::Hcxdumptool,
        iface.to_string(),
        pcap_path.clone(),
        hash_path.clone(),
    );
    cfg.channel = req.channel.filter(|&c| c > 0);
    cfg.frequency_mhz = req.frequency_mhz;
    cfg.target_bssid_hex = Some(bssid_hex.to_string());
    cfg.target_bssid_display = Some(bssid_display.clone());
    cfg.target_essid_hex = req.ssid.as_deref().and_then(encode_essid_hex);
    cfg.passive = false;
    cfg.cycle_timeout = Some(Duration::from_secs(PMKID_CYCLE_SECS));
    cfg.max_attempts = req
        .max_attempts
        .filter(|&n| n > 0)
        .or(Some(pmkid_cycles));
    cfg.retry_delay = Duration::from_millis(450);
    cfg.session_timeout = Some(Duration::from_secs(wpa_timeout_secs.min(60)));

    let app = app_handle.clone();
    let bssid_cb = bssid_display.clone();
    let planned_cb = planned.clone();
    let pcap_cb = pcap_path.clone();
    let hash_cb = hash_path.clone();
    let result = external_audit::run_external_session(&cfg, Arc::clone(stop_flag), move |p| {
        emit_status(
            &app,
            status_from_external_progress(
                p.clone(),
                Some(bssid_cb.clone()),
                Some(pcap_cb.clone()),
                "hcxdumptool",
                Some(hash_cb.clone()),
            ),
        );
        emit_audit_status(
            &app,
            AuditStatusEvent {
                phase: "progress".into(),
                message: p.message.clone(),
                attack_id: Some(planned_cb.id.clone()),
                attack_name: Some(planned_cb.name.clone()),
                attack_index: Some(index),
                attack_total: Some(total),
                attack_progress: Some(p.progress),
                overall_progress: overall_progress(index, total, p.progress),
                attempt: Some(p.attempt),
                messages_seen: p.messages_seen.clone(),
                pmkid: p.pmkid.clone(),
                pcap_path: Some(pcap_cb.clone()),
                hash_file: p.hash_file.clone().or(Some(hash_cb.clone())),
                bssid: Some(bssid_cb.clone()),
                ..Default::default()
            },
        );
    });
    handover.restore_now();

    match result {
        Ok(outcome) if outcome.complete => {
            let hash_file = outcome.hash_file.clone().or(Some(hash_path.clone()));
            let pcap_out = outcome.pcap_path.clone().or(Some(pcap_path.clone()));
            let message = if let Some(pmkid) = &outcome.pmkid {
                format!(
                    "PMKID captured via hcxdumptool ({}) — hash saved to {}",
                    &pmkid[..pmkid.len().min(16)],
                    hash_file.clone().unwrap_or_default()
                )
            } else {
                format!(
                    "Crackable target hash captured via hcxdumptool — hash saved to {}",
                    hash_file.clone().unwrap_or_default()
                )
            };
            AttackOutcome {
                attack_id: attack_id.into(),
                attack_name: planned.name.clone(),
                success: true,
                message,
                pcap_path: pcap_out,
                hash_file,
                pmkid: outcome.pmkid.clone(),
                validated: Some(true),
                validator: Some("hcxpcapngtool".into()),
                ..Default::default()
            }
        }
        Ok(outcome) if outcome.stopped || stop_flag.load(Ordering::Relaxed) => {
            AttackOutcome::failure(attack_id, "PMKID capture stopped.")
        }
        Ok(outcome) => AttackOutcome::failure(
            attack_id,
            format!(
                "PMKID capture failed: {}",
                outcome
                    .error
                    .unwrap_or_else(|| "no PMKID or crackable hash captured".into())
            ),
        ),
        Err(e) => AttackOutcome::failure(attack_id, format!("PMKID capture failed: {}", e)),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_native_handshake_automation(
    req: &AuditAutomationRequest,
    iface: &str,
    bssid_bytes: &[u8; 6],
    bssid_display: &str,
    bssid_hex: &str,
    planned: &PlannedAttack,
    index: u32,
    total: u32,
    pcap_path: String,
    stop_flag: &Arc<AtomicBool>,
    app_handle: &EventSink,
    deauth_count: u32,
    listen_window_ms: u64,
    retry_ms: u64,
    initial_clients: &[[u8; 6]],
    max_attempts: Option<u32>,
    wpa_timeout_secs: u64,
) -> AttackOutcome {
    let attack_id = attack_suite::HANDSHAKE;
    if stop_flag.load(Ordering::Relaxed) {
        return AttackOutcome::failure(attack_id, "4-way handshake capture stopped.");
    }
    if let Some(parent) = Path::new(&pcap_path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok();
        }
    }

    let per_attempt_ms = (listen_window_ms + retry_ms + 350).max(1000);
    let attempts = max_attempts.filter(|&n| n > 0).unwrap_or_else(|| {
        ((wpa_timeout_secs * 1000) / per_attempt_ms).clamp(1, 5000) as u32
    });

    let mut cfg = HandshakeCaptureConfig::new(iface, pcap_path.clone());
    cfg.bssid = Some(*bssid_bytes);
    cfg.channel = req.channel.filter(|&c| c > 0);
    cfg.deauth_count = deauth_count;
    cfg.listen_window = Duration::from_millis(listen_window_ms);
    cfg.retry_delay = Duration::from_millis(retry_ms);
    cfg.initial_clients = initial_clients.to_vec();
    cfg.max_attempts = Some(attempts);
    cfg.passive = false;

    let app = app_handle.clone();
    let bssid_cb = bssid_display.to_string();
    let path_cb = pcap_path.clone();
    let planned_cb = planned.clone();
    let result = audit::capture_handshake(cfg, Arc::clone(stop_flag), move |p| {
        emit_status(
            &app,
            status_from_progress(
                p.clone(),
                Some(bssid_cb.clone()),
                Some(path_cb.clone()),
                "native",
                None,
            ),
        );
        emit_audit_status(
            &app,
            AuditStatusEvent {
                phase: "progress".into(),
                message: p.message.clone(),
                attack_id: Some(planned_cb.id.clone()),
                attack_name: Some(planned_cb.name.clone()),
                attack_index: Some(index),
                attack_total: Some(total),
                attack_progress: Some(p.progress),
                overall_progress: overall_progress(index, total, p.progress),
                attempt: Some(p.attempt),
                messages_seen: p.messages_seen.clone(),
                clients: p.clients.clone(),
                pmkid: p.pmkid.clone(),
                pcap_path: Some(path_cb.clone()),
                bssid: Some(bssid_cb.clone()),
                ..Default::default()
            },
        );
    });

    match result {
        Ok(outcome) if outcome.complete => {
            let pcap = outcome.pcap_path.clone().unwrap_or_else(|| pcap_path.clone());
            let mut hash_file: Option<String> = None;
            if external_audit::command_exists("hcxpcapngtool") {
                let hash_out = crack::hash_file_for_capture(&pcap);
                match external_audit::convert_capture_to_hashes(
                    Path::new(&pcap),
                    Path::new(&hash_out),
                    Some(bssid_hex),
                    None,
                ) {
                    Ok(hashes) if !hashes.is_empty() => hash_file = Some(hash_out),
                    _ => {}
                }
            }
            let tshark_result =
                attack_suite::validate_handshake_with_tshark(Path::new(&pcap), bssid_display);
            let cowpatty_ok = req
                .ssid
                .as_deref()
                .and_then(|ssid| {
                    attack_suite::validate_handshake_with_cowpatty(Path::new(&pcap), ssid)
                })
                .unwrap_or(false);
            let (validated, validator, validated_messages) = match tshark_result {
                Some((true, msgs)) => (Some(true), Some("tshark".to_string()), msgs),
                _other if cowpatty_ok => (
                    Some(true),
                    Some("cowpatty".to_string()),
                    outcome.messages_seen.clone(),
                ),
                Some((false, msgs)) => (
                    Some(outcome.complete),
                    Some("native validation (tshark saw partial)".to_string()),
                    msgs,
                ),
                None => (
                    Some(true),
                    Some("native Rust validation".to_string()),
                    outcome.messages_seen.clone(),
                ),
            };
            let messages: Vec<u8> = if validated_messages.is_empty() {
                outcome.messages_seen.clone()
            } else {
                validated_messages
            };
            let message = format!(
                "WPA 4-way handshake captured ({}) after {} attempt(s){} — raw capture: {}{}",
                format_messages(&messages),
                outcome.attempts,
                validator
                    .as_ref()
                    .map(|v| format!(" · validated by {}", v))
                    .unwrap_or_default(),
                pcap,
                hash_file
                    .as_ref()
                    .map(|h| format!(" · hash: {}", h))
                    .unwrap_or_default()
            );
            AttackOutcome {
                attack_id: attack_id.into(),
                attack_name: planned.name.clone(),
                success: true,
                message,
                pcap_path: Some(pcap),
                hash_file,
                pmkid: outcome.pmkid.clone(),
                validated,
                validator,
                ..Default::default()
            }
        }
        Ok(outcome) => {
            if stop_flag.load(Ordering::Relaxed) {
                AttackOutcome::failure(attack_id, "4-way handshake capture stopped.")
            } else {
                let partial_path = outcome.pcap_path.clone();
                AttackOutcome {
                    attack_id: attack_id.into(),
                    attack_name: planned.name.clone(),
                    success: false,
                    message: format!(
                        "Gave up after {} attempt(s) without a complete 4-way handshake (seen: {}, EAPOL frames: {}){}",
                        outcome.attempts,
                        format_messages(&outcome.messages_seen),
                        outcome.eapol_frames,
                        partial_path
                            .as_ref()
                            .map(|p| format!(" · partial capture: {}", p))
                            .unwrap_or_default()
                    ),
                    pcap_path: partial_path,
                    pmkid: outcome.pmkid.clone(),
                    ..Default::default()
                }
            }
        }
        Err(e) => AttackOutcome::failure(
            attack_id,
            format!("Native handshake capture failed: {}", e),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_handshake_attack(
    req: &AuditAutomationRequest,
    iface: &str,
    bssid_bytes: &[u8; 6],
    bssid_display: &str,
    bssid_hex: &str,
    planned: &PlannedAttack,
    index: u32,
    total: u32,
    stop_flag: &Arc<AtomicBool>,
    app_handle: &EventSink,
) -> AttackOutcome {
    let attack_id = attack_suite::HANDSHAKE;
    let (requested_engine, resolved_engine) = match select_engine(req.engine.as_deref()) {
        Ok(pair) => pair,
        Err(e) => return AttackOutcome::failure(attack_id, format!("{}", e)),
    };

    let deauth_count = req
        .deauth_count
        .unwrap_or(audit::DEFAULT_DEAUTH_COUNT)
        .clamp(1, 50);
    let listen_window_ms = req.listen_window_secs.unwrap_or(3).clamp(1, 30) * 1000;
    let retry_ms = req.retry_delay_ms.unwrap_or(250).clamp(50, 5000);
    let initial_clients = parse_client_hints(&req.clients);
    let wpa_timeout_secs = req
        .wpa_timeout_secs
        .unwrap_or(DEFAULT_WPA_AUTOMATION_TIMEOUT_SECS)
        .clamp(10, 3600);
    let max_attempts = req.max_attempts.filter(|&n| n > 0);

    if stop_flag.load(Ordering::Relaxed) {
        return AttackOutcome::failure(attack_id, "4-way handshake capture stopped.");
    }

    if resolved_engine.is_external() {
        let (pcap_path, hash_path) =
            resolve_capture_paths(None, Some(*bssid_bytes), resolved_engine);
        if let Some(parent) = Path::new(&pcap_path).parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).ok();
            }
        }
        let engine_label = resolved_engine.label();
        let mut handover = external_audit::prepare_interface_for_external(iface);
        let cycle_ms = if resolved_engine == ResolvedEngine::Hcxdumptool {
            listen_window_ms.max(6000)
        } else {
            listen_window_ms.max(2000)
        };
        let mut cfg = ExternalSessionConfig::new(
            resolved_engine,
            iface.to_string(),
            pcap_path.clone(),
            hash_path.clone(),
        );
        cfg.channel = req.channel.filter(|&c| c > 0);
        cfg.frequency_mhz = req.frequency_mhz;
        cfg.target_bssid_hex = Some(bssid_hex.to_string());
        cfg.target_bssid_display = Some(bssid_display.to_string());
        cfg.target_essid_hex = req.ssid.as_deref().and_then(encode_essid_hex);
        cfg.passive = false;
        cfg.deauth_interval = Duration::from_millis(cycle_ms);
        cfg.retry_delay = Duration::from_millis(retry_ms.clamp(150, 2000));
        cfg.session_timeout = Some(Duration::from_secs(wpa_timeout_secs));
        if resolved_engine == ResolvedEngine::Hcxdumptool {
            cfg.cycle_timeout = Some(Duration::from_millis(cycle_ms));
            cfg.max_attempts = Some(
                max_attempts.unwrap_or_else(|| {
                    ((wpa_timeout_secs * 1000) / cycle_ms.max(1)).max(1) as u32
                }),
            );
        }

        let app = app_handle.clone();
        let bssid_cb = bssid_display.to_string();
        let pcap_cb = pcap_path.clone();
        let hash_cb = hash_path.clone();
        let planned_cb = planned.clone();
        let engine_cb = resolved_engine.as_str().to_string();
        let result = external_audit::run_external_session(&cfg, Arc::clone(stop_flag), move |p| {
            emit_status(
                &app,
                status_from_external_progress(
                    p.clone(),
                    Some(bssid_cb.clone()),
                    Some(pcap_cb.clone()),
                    &engine_cb,
                    Some(hash_cb.clone()),
                ),
            );
            emit_audit_status(
                &app,
                AuditStatusEvent {
                    phase: "progress".into(),
                    message: p.message.clone(),
                    attack_id: Some(planned_cb.id.clone()),
                    attack_name: Some(planned_cb.name.clone()),
                    attack_index: Some(index),
                    attack_total: Some(total),
                    attack_progress: Some(p.progress),
                    overall_progress: overall_progress(index, total, p.progress),
                    attempt: Some(p.attempt),
                    messages_seen: p.messages_seen.clone(),
                    pmkid: p.pmkid.clone(),
                    pcap_path: Some(pcap_cb.clone()),
                    hash_file: p.hash_file.clone().or(Some(hash_cb.clone())),
                    bssid: Some(bssid_cb.clone()),
                    ..Default::default()
                },
            );
        });
        handover.restore_now();

        match result {
            Ok(outcome) if outcome.complete => {
                let has_handshake = outcome
                    .hashes
                    .iter()
                    .any(|h| h.kind == "handshake" && h.complete);
                let pcap_out = outcome.pcap_path.clone().or(Some(pcap_path.clone()));
                let hash_file = outcome.hash_file.clone().or(Some(hash_path.clone()));
                let tshark_result = if has_handshake {
                    pcap_out.as_deref().and_then(|p| {
                        attack_suite::validate_handshake_with_tshark(Path::new(p), bssid_display)
                    })
                } else {
                    None
                };
                let cowpatty_ok = if has_handshake {
                    pcap_out
                        .as_deref()
                        .zip(req.ssid.as_deref())
                        .and_then(|(p, ssid)| {
                            attack_suite::validate_handshake_with_cowpatty(Path::new(p), ssid)
                        })
                        .unwrap_or(false)
                } else {
                    false
                };
                let (validated, validator, validated_messages) = if has_handshake {
                    match tshark_result {
                        Some((true, msgs)) => (Some(true), Some("tshark".to_string()), msgs),
                        _other if cowpatty_ok => (
                            Some(true),
                            Some("cowpatty".to_string()),
                            outcome.messages_seen.clone(),
                        ),
                        Some((false, msgs)) => (
                            Some(true),
                            Some("hcxpcapngtool".to_string()),
                            msgs,
                        ),
                        None => (
                            Some(true),
                            Some("hcxpcapngtool".to_string()),
                            outcome.messages_seen.clone(),
                        ),
                    }
                } else {
                    (
                        Some(true),
                        Some("hcxpcapngtool".to_string()),
                        outcome.messages_seen.clone(),
                    )
                };
                let messages: Vec<u8> = if validated_messages.is_empty() {
                    outcome.messages_seen.clone()
                } else {
                    validated_messages
                };
                let message = if has_handshake {
                    format!(
                        "WPA 4-way handshake captured by {} ({}){} — raw capture: {} · hash: {}",
                        engine_label,
                        format_messages(&messages),
                        validator
                            .as_ref()
                            .map(|v| format!(" · validated by {}", v))
                            .unwrap_or_default(),
                        pcap_out.clone().unwrap_or_default(),
                        hash_file.clone().unwrap_or_default()
                    )
                } else if let Some(pmkid) = &outcome.pmkid {
                    format!(
                        "PMKID captured by {} ({}) — hash saved to {} · raw capture: {}",
                        engine_label,
                        &pmkid[..pmkid.len().min(16)],
                        hash_file.clone().unwrap_or_default(),
                        pcap_out.clone().unwrap_or_default()
                    )
                } else {
                    format!(
                        "Crackable target hash captured by {} — hash saved to {}",
                        engine_label,
                        hash_file.clone().unwrap_or_default()
                    )
                };
                AttackOutcome {
                    attack_id: attack_id.into(),
                    attack_name: planned.name.clone(),
                    success: true,
                    message,
                    pcap_path: pcap_out,
                    hash_file,
                    pmkid: outcome.pmkid.clone(),
                    validated,
                    validator,
                    ..Default::default()
                }
            }
            Ok(outcome) if outcome.stopped || stop_flag.load(Ordering::Relaxed) => {
                AttackOutcome::failure(attack_id, "4-way handshake capture stopped.")
            }
            Ok(outcome)
                if requested_engine == AuditEngine::Auto
                    && resolved_engine == ResolvedEngine::Hcxdumptool
                    && !stop_flag.load(Ordering::Relaxed) =>
            {
                let reason = outcome
                    .error
                    .clone()
                    .unwrap_or_else(|| "hcxdumptool ended without a crackable handshake".into());
                emit_audit_status(
                    app_handle,
                    AuditStatusEvent {
                        phase: "progress".into(),
                        message: format!(
                            "hcxdumptool failed ({}). Falling back to native Rust deauth/retry engine…",
                            reason
                        ),
                        attack_id: Some(attack_id.into()),
                        attack_name: Some(planned.name.clone()),
                        attack_index: Some(index),
                        attack_total: Some(total),
                        attack_progress: Some(0.1),
                        overall_progress: overall_progress(index, total, 0.1),
                        bssid: Some(bssid_display.to_string()),
                        ..Default::default()
                    },
                );
                let (native_pcap, _) =
                    resolve_capture_paths(None, Some(*bssid_bytes), ResolvedEngine::Native);
                run_native_handshake_automation(
                    req,
                    iface,
                    bssid_bytes,
                    bssid_display,
                    bssid_hex,
                    planned,
                    index,
                    total,
                    native_pcap,
                    stop_flag,
                    app_handle,
                    deauth_count,
                    listen_window_ms,
                    retry_ms,
                    &initial_clients,
                    max_attempts,
                    wpa_timeout_secs,
                )
            }
            Ok(outcome) => AttackOutcome::failure(
                attack_id,
                format!(
                    "{} failed: {}",
                    engine_label,
                    outcome.error.unwrap_or_else(|| {
                        "ended without a crackable handshake or PMKID".into()
                    })
                ),
            ),
            Err(e) => {
                if requested_engine == AuditEngine::Auto
                    && resolved_engine == ResolvedEngine::Hcxdumptool
                    && !stop_flag.load(Ordering::Relaxed)
                {
                    emit_audit_status(
                        app_handle,
                        AuditStatusEvent {
                            phase: "progress".into(),
                            message: format!(
                                "hcxdumptool failed to start ({}). Falling back to native Rust deauth/retry engine…",
                                e
                            ),
                            attack_id: Some(attack_id.into()),
                            attack_name: Some(planned.name.clone()),
                            attack_index: Some(index),
                            attack_total: Some(total),
                            attack_progress: Some(0.1),
                            overall_progress: overall_progress(index, total, 0.1),
                            bssid: Some(bssid_display.to_string()),
                            ..Default::default()
                        },
                    );
                    let (native_pcap, _) =
                        resolve_capture_paths(None, Some(*bssid_bytes), ResolvedEngine::Native);
                    run_native_handshake_automation(
                        req,
                        iface,
                        bssid_bytes,
                        bssid_display,
                        bssid_hex,
                        planned,
                        index,
                        total,
                        native_pcap,
                        stop_flag,
                        app_handle,
                        deauth_count,
                        listen_window_ms,
                        retry_ms,
                        &initial_clients,
                        max_attempts,
                        wpa_timeout_secs,
                    )
                } else {
                    AttackOutcome::failure(attack_id, format!("{} failed: {}", engine_label, e))
                }
            }
        }
    } else {
        let (pcap_path, _) = resolve_capture_paths(None, Some(*bssid_bytes), ResolvedEngine::Native);
        run_native_handshake_automation(
            req,
            iface,
            bssid_bytes,
            bssid_display,
            bssid_hex,
            planned,
            index,
            total,
            pcap_path,
            stop_flag,
            app_handle,
            deauth_count,
            listen_window_ms,
            retry_ms,
            &initial_clients,
            max_attempts,
            wpa_timeout_secs,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_wps_attack(
    req: &AuditAutomationRequest,
    iface: &str,
    bssid_display: &str,
    bssid_hex: &str,
    planned: &PlannedAttack,
    index: u32,
    total: u32,
    stop_flag: &Arc<AtomicBool>,
    app_handle: &EventSink,
) -> AttackOutcome {
    let opts = req.wps.normalized();
    let ts = timestamp_secs();
    let session_dir = resolve_captures_dir().join(format!(
        "aether_wps_{}_{}_{}",
        bssid_hex, ts, planned.id
    ));
    let pixie_timeout = Duration::from_secs(opts.pixie_timeout_secs);
    let params = attack_suite::WpsAttackParams {
        interface: iface.to_string(),
        bssid: bssid_display.to_string(),
        essid: req.ssid.clone().unwrap_or_default(),
        channel: req.channel.filter(|&c| c > 0),
        attack_id: planned.id.clone(),
        tool: opts.tool.clone(),
        pixie_timeout,
        ignore_locks: opts.ignore_locks,
        session_dir,
    };
    let app = app_handle.clone();
    let planned_cb = planned.clone();
    let bssid_cb = bssid_display.to_string();
    let outcome = attack_suite::run_wps_attack(&params, Arc::clone(stop_flag), move |p| {
        emit_audit_status(
            &app,
            AuditStatusEvent {
                phase: "progress".into(),
                message: p.message.clone(),
                attack_id: Some(planned_cb.id.clone()),
                attack_name: Some(planned_cb.name.clone()),
                attack_index: Some(index),
                attack_total: Some(total),
                attack_progress: Some(p.progress),
                overall_progress: overall_progress(index, total, p.progress),
                attempt: p.attempt,
                pin: p.pin.clone(),
                psk: p.psk.clone(),
                bssid: Some(bssid_cb.clone()),
                ..Default::default()
            },
        );
    });
    // Persist cracked WPS credentials next to captures as loot.
    if outcome.success && (outcome.wps_pin.is_some() || outcome.wps_psk.is_some()) {
        let dir = resolve_captures_dir();
        let _ = std::fs::create_dir_all(&dir);
        let loot_path = dir.join(format!(
            "aether_wps_{}_{}_{}.txt",
            bssid_hex, ts, planned.id
        ));
        let content = format!(
            "bssid={}\nssid={}\npin={}\npsk={}\nattack={}\n",
            bssid_display,
            req.ssid.clone().unwrap_or_default(),
            outcome.wps_pin.clone().unwrap_or_default(),
            outcome.wps_psk.clone().unwrap_or_default(),
            planned.id
        );
        let _ = std::fs::write(loot_path, content);
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
fn execute_wep_attack(
    req: &AuditAutomationRequest,
    iface: &str,
    bssid_display: &str,
    bssid_hex: &str,
    planned: &PlannedAttack,
    index: u32,
    total: u32,
    stop_flag: &Arc<AtomicBool>,
    app_handle: &EventSink,
) -> AttackOutcome {
    let opts = req.wep.normalized();
    let ts = timestamp_secs();
    let workdir = resolve_captures_dir()
        .join(format!("aether_wep_{}_{}", bssid_hex, ts))
        .join(&planned.id);
    let params = attack_suite::WepAttackParams {
        interface: iface.to_string(),
        bssid: bssid_display.to_string(),
        essid: req.ssid.clone().unwrap_or_default(),
        channel: req.channel.filter(|&c| c > 0),
        attack_id: planned.id.clone(),
        pps: opts.pps,
        iv_threshold: opts.iv_threshold,
        timeout: Duration::from_secs(opts.timeout_secs),
        crack_restart: Duration::from_secs(opts.crack_restart_secs),
        stale_restart: Duration::from_secs(opts.stale_restart_secs),
        workdir,
    };
    let app = app_handle.clone();
    let planned_cb = planned.clone();
    let bssid_cb = bssid_display.to_string();
    let mut outcome = attack_suite::run_wep_attack(&params, Arc::clone(stop_flag), move |p| {
        emit_audit_status(
            &app,
            AuditStatusEvent {
                phase: "progress".into(),
                message: p.message.clone(),
                attack_id: Some(planned_cb.id.clone()),
                attack_name: Some(planned_cb.name.clone()),
                attack_index: Some(index),
                attack_total: Some(total),
                attack_progress: Some(p.progress),
                overall_progress: overall_progress(index, total, p.progress),
                attempt: p.attempt,
                ivs: p.ivs,
                clients: p.clients.clone(),
                ivs_path: p.ivs_path.clone(),
                key_hex: p.key_hex.clone(),
                key_ascii: p.key_ascii.clone(),
                bssid: Some(bssid_cb.clone()),
                ..Default::default()
            },
        );
    });
    // Keep collected IVs as durable loot in the captures folder, and write
    // the cracked WEP key alongside them when recovered.
    let dir = resolve_captures_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Some(src) = outcome.ivs_path.clone() {
        if Path::new(&src).is_file() {
            let dst = dir.join(format!(
                "aether_wep_{}_{}_{}.ivs",
                bssid_hex, ts, planned.id
            ));
            if std::fs::copy(&src, &dst).is_ok() {
                outcome.ivs_path = Some(dst.to_string_lossy().to_string());
            }
        }
    }
    if outcome.success {
        if let Some(key_hex) = &outcome.key_hex {
            let key_path = dir.join(format!(
                "aether_wep_{}_{}_{}.key.txt",
                bssid_hex, ts, planned.id
            ));
            let content = format!(
                "bssid={}\nssid={}\nkey_hex={}\nkey_ascii={}\nivs_count={}\nattack={}\n",
                bssid_display,
                req.ssid.clone().unwrap_or_default(),
                key_hex,
                outcome.key_ascii.clone().unwrap_or_default(),
                outcome.ivs_count.unwrap_or(0),
                planned.id
            );
            let _ = std::fs::write(key_path, content);
        }
    }
    outcome
}

fn run_automation_worker(
    req: AuditAutomationRequest,
    plan: AttackPlan,
    stop_flag: Arc<AtomicBool>,
    app_handle: EventSink,
    cap_state_arc: Arc<Mutex<Option<CaptureHandle>>>,
) {
    let iface = req.interface.trim().to_string();
    let bssid_bytes = match parse_mac(&req.bssid) {
        Ok(mac) => mac,
        Err(e) => {
            emit_audit_status(
                &app_handle,
                AuditStatusEvent {
                    phase: "error".into(),
                    message: format!("{}", e),
                    overall_progress: 0.0,
                    ..Default::default()
                },
            );
            return;
        }
    };
    let bssid_display = audit::format_mac(&bssid_bytes);
    let bssid_hex = audit::format_mac_hex(&bssid_bytes).to_ascii_lowercase();
    let total = plan.attacks.len() as u32;
    let mut results: Vec<AttackResultInfo> = Vec::new();
    let mut success_found = false;
    let mut stopped = false;

    // Pause the beacon sniffer for exclusive interface ownership, resuming it
    // via the RAII guard when the automation finishes/panics.
    let paused = capture_commands::pause_capture_for_external(&cap_state_arc, &iface);
    let _pause_guard = PauseResumeGuard {
        paused,
        cap_state: Arc::clone(&cap_state_arc),
        app: app_handle.clone(),
    };

    let original_mode = external_audit::query_interface_mode(&iface);
    let requested_engine = AuditEngine::parse(req.engine.as_deref()).unwrap_or(AuditEngine::Auto);
    let resolved_engine = external_audit::resolve_engine(requested_engine).ok();
    let has_wep_or_wps = plan
        .attacks
        .iter()
        .any(|a| a.group == "wep" || a.group == "wps");
    let has_native_handshake = plan.attacks.iter().any(|a| a.id == attack_suite::HANDSHAKE)
        && resolved_engine == Some(ResolvedEngine::Native);
    let needs_monitor = has_wep_or_wps || has_native_handshake;
    let mut changed_mode = false;
    if needs_monitor && original_mode.as_deref() != Some("monitor") {
        if let Err(e) = external_audit::ensure_monitor_mode(&iface) {
            emit_audit_status(
                &app_handle,
                AuditStatusEvent {
                    phase: "error".into(),
                    message: format!("Could not prepare {}: {}", iface, e),
                    overall_progress: 0.0,
                    ..Default::default()
                },
            );
            return;
        }
        changed_mode = true;
    }

    emit_audit_status(
        &app_handle,
        AuditStatusEvent {
            phase: "setup".into(),
            message: format!(
                "Automated audit armed on {} — {} target plan: {}",
                iface, plan.protocol_label, plan.summary
            ),
            attack_total: Some(total),
            overall_progress: 0.0,
            bssid: Some(bssid_display.clone()),
            plan: plan.attacks.clone(),
            ..Default::default()
        },
    );

    for (idx, planned) in plan.attacks.iter().enumerate() {
        let index = idx as u32 + 1;
        if stop_flag.load(Ordering::Relaxed) {
            stopped = true;
            break;
        }
        emit_audit_status(
            &app_handle,
            AuditStatusEvent {
                phase: "attack-start".into(),
                message: format!(
                    "[{}/{}] Running {} — {}",
                    index, total, planned.name, planned.tool
                ),
                attack_id: Some(planned.id.clone()),
                attack_name: Some(planned.name.clone()),
                attack_index: Some(index),
                attack_total: Some(total),
                attack_progress: Some(0.0),
                overall_progress: overall_progress(index, total, 0.0),
                bssid: Some(bssid_display.clone()),
                results: results.clone(),
                ..Default::default()
            },
        );

        let outcome = match planned.id.as_str() {
            attack_suite::PMKID => execute_pmkid_attack(
                &req,
                &iface,
                &bssid_bytes,
                &bssid_hex,
                planned,
                index,
                total,
                &stop_flag,
                &app_handle,
            ),
            attack_suite::HANDSHAKE => execute_handshake_attack(
                &req,
                &iface,
                &bssid_bytes,
                &bssid_display,
                &bssid_hex,
                planned,
                index,
                total,
                &stop_flag,
                &app_handle,
            ),
            attack_suite::WPS_PIXIE | attack_suite::WPS_PIN => execute_wps_attack(
                &req,
                &iface,
                &bssid_display,
                &bssid_hex,
                planned,
                index,
                total,
                &stop_flag,
                &app_handle,
            ),
            _ => execute_wep_attack(
                &req,
                &iface,
                &bssid_display,
                &bssid_hex,
                planned,
                index,
                total,
                &stop_flag,
                &app_handle,
            ),
        };

        let result = AttackResultInfo::from(&outcome);
        let success = outcome.success;
        results.push(result.clone());

        emit_audit_status(
            &app_handle,
            AuditStatusEvent {
                phase: if success {
                    "attack-complete".into()
                } else {
                    "attack-failed".into()
                },
                message: outcome.message.clone(),
                attack_id: Some(planned.id.clone()),
                attack_name: Some(planned.name.clone()),
                attack_index: Some(index),
                attack_total: Some(total),
                attack_progress: Some(1.0),
                overall_progress: overall_progress(index, total, 1.0),
                success: Some(success),
                bssid: Some(bssid_display.clone()),
                ivs: outcome.ivs_count,
                ivs_path: outcome.ivs_path.clone(),
                pcap_path: outcome.pcap_path.clone(),
                hash_file: outcome.hash_file.clone(),
                pin: outcome.wps_pin.clone(),
                psk: outcome.wps_psk.clone(),
                key_hex: outcome.key_hex.clone(),
                key_ascii: outcome.key_ascii.clone(),
                pmkid: outcome.pmkid.clone(),
                result: Some(result),
                results: results.clone(),
                ..Default::default()
            },
        );

        if success {
            success_found = true;
            break;
        }
        if stop_flag.load(Ordering::Relaxed) {
            stopped = true;
            break;
        }
    }

    if changed_mode {
        if let Some(mode) = original_mode.as_deref() {
            if !external_audit::switch_interface_mode(&iface, mode) {
                warn!("Could not restore {} to {} mode after audit.", iface, mode);
            }
        }
    }

    if success_found {
        let last_success = results.iter().rev().find(|r| r.success).cloned();
        let message = last_success
            .as_ref()
            .map(|r| format!("Automated audit succeeded: {}", r.message))
            .unwrap_or_else(|| "Automated audit succeeded.".into());
        emit_audit_status(
            &app_handle,
            AuditStatusEvent {
                phase: "complete".into(),
                message,
                attack_total: Some(total),
                overall_progress: 1.0,
                success: Some(true),
                bssid: Some(bssid_display.clone()),
                result: last_success,
                results,
                ..Default::default()
            },
        );
    } else if stopped || stop_flag.load(Ordering::Relaxed) {
        emit_audit_status(
            &app_handle,
            AuditStatusEvent {
                phase: "stopped".into(),
                message: "Automated audit stopped.".into(),
                attack_total: Some(total),
                overall_progress: 0.0,
                success: Some(false),
                bssid: Some(bssid_display.clone()),
                results,
                ..Default::default()
            },
        );
    } else {
        emit_audit_status(
            &app_handle,
            AuditStatusEvent {
                phase: "complete".into(),
                message: format!(
                    "Automated audit finished — none of the {} selected attack(s) succeeded.",
                    total
                ),
                attack_total: Some(total),
                overall_progress: 1.0,
                success: Some(false),
                bssid: Some(bssid_display.clone()),
                results,
                ..Default::default()
            },
        );
    }
}

fn run_pwnagotchi_worker(
    cfg: PwnagotchiConfig,
    stop_flag: Arc<AtomicBool>,
    app_handle: EventSink,
    cap_state_arc: Arc<Mutex<Option<CaptureHandle>>>,
) {
    let paused = capture_commands::pause_capture_for_external(&cap_state_arc, &cfg.interface);
    let _pause_guard = PauseResumeGuard {
        paused,
        cap_state: Arc::clone(&cap_state_arc),
        app: app_handle.clone(),
    };
    let mut handover = external_audit::prepare_interface_for_external(&cfg.interface);

    let last_status: Arc<Mutex<Option<PwnagotchiStatus>>> = Arc::new(Mutex::new(None));
    let last_status_cb = Arc::clone(&last_status);
    let app_cb = app_handle.clone();
    let result = pwnagotchi::run_pwnagotchi(&cfg, Arc::clone(&stop_flag), move |status| {
        if let Ok(mut slot) = last_status_cb.lock() {
            *slot = Some(status.clone());
        }
        let _ = app_cb.emit("pwnagotchi-status", status);
    });
    handover.restore_now();

    match result {
        Ok(outcome) => {
            let previous = last_status.lock().ok().and_then(|mut slot| slot.take());
            let mut final_status = previous.unwrap_or_else(|| PwnagotchiStatus {
                running: false,
                phase: "complete".into(),
                message: String::new(),
                epoch: 0,
                elapsed_secs: 0,
                mode: if cfg.active { "active".into() } else { "passive".into() },
                mood: "awake".into(),
                face: pwnagotchi::PWN_FACE_AWAKE.into(),
                hashes_count: 0,
                handshakes_count: 0,
                pmkids_count: 0,
                bssids_count: 0,
                captured_bytes: 0,
                whitelist_count: 0,
                parts: 0,
                capture_path: Some(cfg.capture_path.clone()),
                hash_path: None,
                last_pmkid: None,
                last_bssid: None,
                last_essid: None,
                last_event: None,
            });
            final_status.running = false;
            final_status.phase = if outcome.error.is_some() {
                "error".to_string()
            } else if outcome.stopped {
                "stopped".to_string()
            } else {
                "complete".to_string()
            };
            final_status.elapsed_secs = outcome.elapsed.as_secs();
            final_status.mode = if cfg.active { "active".into() } else { "passive".into() };
            final_status.hashes_count = outcome.hashes.len() as u32;
            final_status.handshakes_count = outcome
                .hashes
                .iter()
                .filter(|h| h.kind == "handshake")
                .count() as u32;
            final_status.pmkids_count = outcome
                .hashes
                .iter()
                .filter(|h| h.kind == "pmkid")
                .count() as u32;
            let bssids: std::collections::HashSet<&str> = outcome
                .hashes
                .iter()
                .filter_map(|h| h.bssid_hex.as_deref())
                .collect();
            final_status.bssids_count = bssids.len() as u32;
            let last_hash = outcome.hashes.last();
            final_status.last_pmkid = last_hash.and_then(|h| h.pmkid.clone());
            final_status.last_bssid = last_hash.and_then(|h| h.bssid.clone());
            final_status.last_essid = last_hash.and_then(|h| {
                if h.essid.is_empty() {
                    None
                } else {
                    Some(h.essid.clone())
                }
            });
            final_status.capture_path = outcome.capture_path.clone();
            final_status.hash_path = outcome.hash_path.clone();
            final_status.parts = outcome.parts.len() as u32;
            final_status.captured_bytes = outcome
                .parts
                .iter()
                .filter_map(|p| std::fs::metadata(p).ok())
                .map(|m| m.len())
                .sum();
            final_status.last_event = outcome.error.clone().or(Some(
                if outcome.stopped {
                    "Pwnagotchi session stopped".into()
                } else {
                    "Pwnagotchi session ended".into()
                },
            ));
            final_status.message = if let Some(err) = &outcome.error {
                format!("Pwnagotchi mode failed: {}", err)
            } else {
                format!(
                    "Pwnagotchi mode {} after {}s — {} crackable hash(es) collected{}",
                    if outcome.stopped { "stopped" } else { "finished" },
                    outcome.elapsed.as_secs(),
                    outcome.hashes.len(),
                    outcome
                        .hash_path
                        .as_ref()
                        .map(|p| format!(" · hash file: {}", p))
                        .unwrap_or_default()
                )
            };
            let _ = app_handle.emit("pwnagotchi-status", final_status);
        }
        Err(e) => {
            let _ = app_handle.emit(
                "pwnagotchi-status",
                PwnagotchiStatus::error(format!("Pwnagotchi mode failed: {}", e)),
            );
        }
    }
}

/// Return the wifite-style attack catalog with descriptions and tool mapping.
#[tauri::command]
pub async fn get_attack_catalog() -> Result<AttackCatalog, AetherError> {
    Ok(attack_suite::attack_catalog())
}

/// Preview the protocol-aware attack plan for a target + include/exclude selection.
#[tauri::command]
pub async fn plan_audit_attacks(
    security: Option<String>,
    wps_advertised: Option<bool>,
    selection: Option<AttackSelection>,
) -> Result<AttackPlan, AetherError> {
    let protocol = TargetProtocol::parse(security.as_deref());
    Ok(attack_suite::build_attack_plan(
        protocol,
        wps_advertised.unwrap_or(false),
        &selection.unwrap_or_default(),
    ))
}

/// Core automated audit launcher callable from both Tauri and web server.
#[allow(clippy::too_many_arguments)]
pub async fn start_audit_automation_impl(
    request: AuditAutomationRequest,
    state: &AuditAutomationState,
    eapol_state: &EapolCaptureState,
    pwnagotchi_state: &PwnagotchiState,
    capture_state: &CaptureState,
    app_handle: EventSink,
) -> Result<AuditRunResult, AetherError> {
    info!(
        "[cmd] start_audit_automation: iface={}, bssid={}, security={:?}, wps={}, engine={:?}",
        request.interface, request.bssid, request.security, request.wps_advertised, request.engine
    );

    if request.interface.trim().is_empty() {
        return Err(AetherError::InterfaceNotFound("empty interface name".into()));
    }
    let _mac = parse_mac(&request.bssid)?;
    // Validate engine string early (e.g. reject typos).
    let _ = select_engine(request.engine.as_deref())?;

    ensure_audit_slot_free(&state.0, &eapol_state.0, &pwnagotchi_state.0)?;

    let protocol = TargetProtocol::parse(request.security.as_deref());
    let plan = attack_suite::build_attack_plan(protocol, request.wps_advertised, &request.selection);
    if plan.attacks.is_empty() {
        return Err(AetherError::CommandFailed {
            command: "start_audit_automation".into(),
            detail: format!(
                "No compatible attacks selected for {} target. {}{}",
                plan.protocol_label,
                plan.note
                    .as_ref()
                    .map(|n| format!("{} ", n))
                    .unwrap_or_default(),
                if plan.skipped.is_empty() {
                    String::new()
                } else {
                    format!(
                        "Skipped: {}.",
                        plan.skipped
                            .iter()
                            .map(|s| format!("{} ({})", s.name, s.reason))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            ),
        });
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&stop_flag);
    let state_arc = Arc::clone(&state.0);
    {
        let mut guard = state_arc
            .lock()
            .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;
        if guard.is_some() {
            return Err(AetherError::CaptureAlreadyRunning("Automated audit".into()));
        }
        *guard = Some(stop_flag);
    }
    let session_guard = EapolSessionGuard {
        state: Arc::clone(&state_arc),
        token: Arc::clone(&flag_clone),
    };
    let cap_state_arc = Arc::clone(&capture_state.0);
    let app = app_handle.clone();
    let plan_for_thread = plan.clone();
    let plan_summary = plan.summary.clone();
    std::thread::spawn(move || {
        let _guard = session_guard;
        run_automation_worker(
            request,
            plan_for_thread,
            flag_clone,
            app,
            cap_state_arc,
        );
    });

    Ok(AuditRunResult {
        success: true,
        message: format!(
            "Automated audit started against {} — execution order: {}",
            audit::format_mac(&_mac),
            plan_summary
        ),
        plan,
    })
}

/// Start a wifite-style automated audit: runs the selected attacks in order
/// (auto-selected by target protocol) until one succeeds, a timeout expires, or
/// Stop is pressed. Emits `"audit-status"` events.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn start_audit_automation(
    request: AuditAutomationRequest,
    state: tauri::State<'_, AuditAutomationState>,
    eapol_state: tauri::State<'_, EapolCaptureState>,
    pwnagotchi_state: tauri::State<'_, PwnagotchiState>,
    capture_state: tauri::State<'_, CaptureState>,
    app_handle: tauri::AppHandle,
) -> Result<AuditRunResult, AetherError> {
    start_audit_automation_impl(
        request,
        state.inner(),
        eapol_state.inner(),
        pwnagotchi_state.inner(),
        capture_state.inner(),
        EventSink::from_tauri(app_handle),
    )
    .await
}

/// Core stop handler for automated audit.
pub async fn stop_audit_automation_impl(
    state: &AuditAutomationState,
) -> Result<AuditControlResult, AetherError> {
    info!("[cmd] stop_audit_automation");
    let guard = state
        .0
        .lock()
        .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;
    match guard.as_ref() {
        Some(flag) => {
            flag.store(true, Ordering::SeqCst);
            Ok(AuditControlResult {
                success: true,
                message: "Stopping automated audit…".into(),
            })
        }
        None => Ok(AuditControlResult {
            success: true,
            message: "No automated audit was running.".into(),
        }),
    }
}

/// Stop the running automated audit (the current tool is terminated cleanly).
#[tauri::command]
pub async fn stop_audit_automation(
    state: tauri::State<'_, AuditAutomationState>,
) -> Result<AuditControlResult, AetherError> {
    stop_audit_automation_impl(state.inner()).await
}

/// Core Pwnagotchi launcher callable from both Tauri and web server.
#[allow(clippy::too_many_arguments)]
pub async fn start_pwnagotchi_impl(
    request: PwnagotchiRequest,
    state: &PwnagotchiState,
    eapol_state: &EapolCaptureState,
    automation_state: &AuditAutomationState,
    capture_state: &CaptureState,
    app_handle: EventSink,
) -> Result<PwnagotchiStartResult, AetherError> {
    let iface = request.interface.trim().to_string();
    info!(
        "[cmd] start_pwnagotchi: iface={}, active={:?}, whitelist={}, channels={:?}",
        iface,
        request.active,
        request.whitelist_bssids.len(),
        request.channels
    );
    if iface.is_empty() {
        return Err(AetherError::InterfaceNotFound("empty interface name".into()));
    }
    ensure_audit_slot_free(&automation_state.0, &eapol_state.0, &state.0)?;

    let dir = resolve_captures_dir();
    std::fs::create_dir_all(&dir).ok();
    let ts = timestamp_secs();
    let capture_path = dir
        .join(format!("aether_pwnagotchi_{}.pcapng", ts))
        .to_string_lossy()
        .to_string();
    let hash_path = crack::hash_file_for_capture(&capture_path);

    let cfg = PwnagotchiConfig {
        interface: iface.clone(),
        capture_path: capture_path.clone(),
        hash_path: hash_path.clone(),
        active: request.active.unwrap_or(true),
        whitelist_bssids: request.whitelist_bssids.clone(),
        channels: request.channels.clone(),
        channel_dwell_secs: request.channel_dwell_secs,
        recon_time_secs: request.recon_time_secs,
        probe_interval_ms: None,
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&stop_flag);
    let state_arc = Arc::clone(&state.0);
    {
        let mut guard = state_arc
            .lock()
            .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;
        if guard.is_some() {
            return Err(AetherError::CaptureAlreadyRunning("Pwnagotchi mode".into()));
        }
        *guard = Some(stop_flag);
    }
    let session_guard = EapolSessionGuard {
        state: Arc::clone(&state_arc),
        token: Arc::clone(&flag_clone),
    };
    let cap_state_arc = Arc::clone(&capture_state.0);
    let app = app_handle.clone();
    std::thread::spawn(move || {
        let _guard = session_guard;
        run_pwnagotchi_worker(cfg, flag_clone, app, cap_state_arc);
    });

    Ok(PwnagotchiStartResult {
        success: true,
        message: format!(
            "Pwnagotchi mode started on {} — {} · collecting handshakes/PMKIDs into {}",
            iface,
            if request.active.unwrap_or(true) {
                "active (assoc/PMKID + deauth + passive sniff)"
            } else {
                "passive sniff only"
            },
            capture_path
        ),
        capture_path,
        hash_path,
    })
}

/// Start Pwnagotchi mode: continuous passive/active collection of handshakes
/// and PMKIDs while hopping channels (ported from jayofelony/pwnagotchi v2.9.2).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn start_pwnagotchi(
    request: PwnagotchiRequest,
    state: tauri::State<'_, PwnagotchiState>,
    eapol_state: tauri::State<'_, EapolCaptureState>,
    automation_state: tauri::State<'_, AuditAutomationState>,
    capture_state: tauri::State<'_, CaptureState>,
    app_handle: tauri::AppHandle,
) -> Result<PwnagotchiStartResult, AetherError> {
    start_pwnagotchi_impl(
        request,
        state.inner(),
        eapol_state.inner(),
        automation_state.inner(),
        capture_state.inner(),
        EventSink::from_tauri(app_handle),
    )
    .await
}

/// Core stop handler for Pwnagotchi mode.
pub async fn stop_pwnagotchi_impl(
    state: &PwnagotchiState,
) -> Result<AuditControlResult, AetherError> {
    info!("[cmd] stop_pwnagotchi");
    let guard = state
        .0
        .lock()
        .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;
    match guard.as_ref() {
        Some(flag) => {
            flag.store(true, Ordering::SeqCst);
            Ok(AuditControlResult {
                success: true,
                message: "Stopping Pwnagotchi mode…".into(),
            })
        }
        None => Ok(AuditControlResult {
            success: true,
            message: "Pwnagotchi mode was not running.".into(),
        }),
    }
}

/// Stop Pwnagotchi mode and harvest any hashes collected so far.
#[tauri::command]
pub async fn stop_pwnagotchi(
    state: tauri::State<'_, PwnagotchiState>,
) -> Result<AuditControlResult, AetherError> {
    stop_pwnagotchi_impl(state.inner()).await
}

// ─────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────

/// Parse a MAC address string like "AA:BB:CC:DD:EE:FF" into 6 bytes.
fn parse_mac(mac_str: &str) -> Result<[u8; 6], AetherError> {
    let trimmed = mac_str.trim();
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() != 6 {
        return Err(AetherError::CommandFailed {
            command: "parse_mac".into(),
            detail: format!(
                "Invalid MAC address format: '{}'. Expected XX:XX:XX:XX:XX:XX",
                trimmed
            ),
        });
    }

    let mut bytes = [0u8; 6];
    for (i, part) in parts.iter().enumerate() {
        if part.len() != 2 {
            return Err(AetherError::CommandFailed {
                command: "parse_mac".into(),
                detail: format!("Invalid hex byte '{}' in MAC address '{}'", part, trimmed),
            });
        }
        bytes[i] = u8::from_str_radix(part, 16).map_err(|_| AetherError::CommandFailed {
            command: "parse_mac".into(),
            detail: format!("Invalid hex byte '{}' in MAC address '{}'", part, trimmed),
        })?;
    }

    Ok(bytes)
}

/// Resolve the captures output directory outside `src-tauri/` so `cargo tauri dev`'s
/// file watcher never detects new `.pcap` files and restarts the app mid-capture.
pub(crate) fn resolve_captures_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("AETHER_CAPTURES_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        if cwd.file_name().and_then(|n| n.to_str()) == Some("src-tauri") {
            if let Some(parent) = cwd.parent() {
                return parent.join("captures");
            }
        }
        return cwd.join("captures");
    }

    PathBuf::from("./captures")
}

fn timestamp_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Extract a formatted MAC address from a filename like `aether_AABBCCDDEEFF_1771793599.pcap(ng)`.
fn parse_bssid_from_filename(filename: &str) -> Option<String> {
    let stem = filename
        .strip_suffix(".pcapng")
        .or_else(|| filename.strip_suffix(".pcap"))?;
    let parts: Vec<&str> = stem.split('_').collect();
    if parts.len() >= 3 && parts[0] == "aether" && parts[1].len() == 12 {
        let hex = parts[1];
        if hex.chars().all(|c| c.is_ascii_hexdigit()) {
            let formatted = (0..6)
                .map(|i| hex[i * 2..i * 2 + 2].to_ascii_uppercase())
                .collect::<Vec<_>>()
                .join(":");
            return Some(formatted);
        }
    }
    None
}

/// Temporarily lock the main capture hopper to the target channel.
/// Returns the previous lock value so it can be restored afterwards.
fn acquire_channel_lock(
    capture_state: &Arc<Mutex<Option<CaptureHandle>>>,
    channel: Option<u16>,
) -> Option<Option<u16>> {
    let ch = channel?;
    let guard = capture_state.lock().ok()?;
    let handle = guard.as_ref().filter(|h| h.is_active())?;
    let prev = handle.channel_lock();
    handle.set_channel_lock(Some(ch));
    Some(prev)
}

fn restore_channel_lock(
    capture_state: &Arc<Mutex<Option<CaptureHandle>>>,
    prev: Option<Option<u16>>,
) {
    let Some(prev) = prev else {
        return;
    };
    if let Ok(guard) = capture_state.lock() {
        if let Some(handle) = guard.as_ref().filter(|h| h.is_active()) {
            handle.set_channel_lock(prev);
        }
    }
}

fn format_messages(messages: &[u8]) -> String {
    if messages.is_empty() {
        "none".to_string()
    } else {
        messages
            .iter()
            .map(|m| format!("M{}", m))
            .collect::<Vec<_>>()
            .join("+")
    }
}

fn emit_status(app: &EventSink, status: CaptureOperationStatus) {
    let _ = app.emit("eapol-status", status);
}

#[allow(clippy::too_many_arguments)]
fn status_from_progress(
    p: CaptureProgress,
    bssid: Option<String>,
    pcap_path: Option<String>,
    engine: &str,
    hash_file: Option<String>,
) -> CaptureOperationStatus {
    CaptureOperationStatus {
        phase: p.phase,
        message: p.message,
        progress: p.progress,
        bssid,
        pcap_path,
        attempt: Some(p.attempt),
        messages_seen: p.messages_seen,
        eapol_frames: Some(p.eapol_frames),
        clients: p.clients,
        pmkid: p.pmkid,
        engine: Some(engine.to_string()),
        hash_file,
    }
}

fn status_from_external_progress(
    p: ExternalProgress,
    bssid: Option<String>,
    pcap_path: Option<String>,
    engine: &str,
    default_hash_file: Option<String>,
) -> CaptureOperationStatus {
    CaptureOperationStatus {
        phase: p.phase,
        message: p.message,
        progress: p.progress,
        bssid,
        pcap_path,
        attempt: Some(p.attempt),
        messages_seen: p.messages_seen,
        eapol_frames: Some(p.eapol_frames),
        clients: p.clients,
        pmkid: p.pmkid,
        engine: Some(engine.to_string()),
        hash_file: p.hash_file.or(default_hash_file),
    }
}

// ─────────────────────────────────────────────────
// Capture session request / engine resolution
// ─────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct SessionRequest {
    interface: String,
    target_mac: Option<[u8; 6]>,
    target_bssid_str: Option<String>,
    target_essid_hex: Option<String>,
    target_channel: Option<u16>,
    frequency_mhz: Option<u16>,
    pcap_path: String,
    hash_path: String,
    passive: bool,
    deauth_count: u32,
    listen_window_ms: u64,
    retry_ms: u64,
    initial_clients: Vec<[u8; 6]>,
    max_attempts: Option<u32>,
    requested_engine: AuditEngine,
    resolved_engine: ResolvedEngine,
}

impl SessionRequest {
    fn target_bssid_hex(&self) -> Option<String> {
        self.target_mac
            .map(|mac| audit::format_mac_hex(&mac).to_ascii_lowercase())
    }
}

fn encode_essid_hex(ssid: &str) -> Option<String> {
    let trimmed = ssid.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(external_audit::hex_encode_bytes(trimmed.as_bytes()))
    }
}

/// Resolve the capture output paths for the selected engine (capture + sidecar .22000).
fn resolve_capture_paths(
    output_path: Option<String>,
    target_mac: Option<[u8; 6]>,
    resolved: ResolvedEngine,
) -> (String, String) {
    let ext = resolved.capture_extension();
    let capture = match output_path {
        Some(path) if !path.trim().is_empty() => {
            let mut path = PathBuf::from(path.trim());
            let current_ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if resolved == ResolvedEngine::Hcxdumptool && current_ext != "pcapng" {
                path.set_extension("pcapng");
            }
            path.to_string_lossy().to_string()
        }
        _ => {
            let dir = resolve_captures_dir();
            std::fs::create_dir_all(&dir).ok();
            let ts = timestamp_secs();
            let stem = match target_mac {
                Some(mac) => format!("aether_{}_{}", audit::format_mac_hex(&mac), ts),
                None => format!("aether_handshake_{}", ts),
            };
            dir.join(format!("{}.{}", stem, ext))
                .to_string_lossy()
                .to_string()
        }
    };
    let hash_path = crack::hash_file_for_capture(&capture);
    (capture, hash_path)
}

fn select_engine(engine: Option<&str>) -> Result<(AuditEngine, ResolvedEngine), AetherError> {
    let requested = AuditEngine::parse(engine).map_err(|detail| AetherError::CommandFailed {
        command: "audit_engine".into(),
        detail,
    })?;
    let resolved =
        external_audit::resolve_engine(requested).map_err(|detail| AetherError::CommandFailed {
            command: "audit_engine".into(),
            detail,
        })?;
    Ok((requested, resolved))
}

// ─────────────────────────────────────────────────
// Native engine worker
// ─────────────────────────────────────────────────

fn run_native_worker(
    req: SessionRequest,
    stop_flag: Arc<AtomicBool>,
    app_handle: EventSink,
    caption_state: Arc<Mutex<Option<CaptureHandle>>>,
) {
    let prev_lock = acquire_channel_lock(&caption_state, req.target_channel);
    let engine = "native";

    let mut cfg = HandshakeCaptureConfig::new(req.interface.clone(), req.pcap_path.clone());
    cfg.bssid = req.target_mac;
    cfg.channel = req.target_channel;
    cfg.deauth_count = req.deauth_count;
    cfg.listen_window = std::time::Duration::from_millis(req.listen_window_ms);
    cfg.retry_delay = std::time::Duration::from_millis(req.retry_ms);
    cfg.initial_clients = req.initial_clients.clone();
    cfg.max_attempts = req.max_attempts;
    cfg.passive = req.passive;

    let handle_cb = app_handle.clone();
    let bssid_cb = req.target_bssid_str.clone();
    let path_cb = req.pcap_path.clone();
    let result = audit::capture_handshake(cfg, Arc::clone(&stop_flag), move |p| {
        emit_status(
            &handle_cb,
            status_from_progress(p, bssid_cb.clone(), Some(path_cb.clone()), engine, None),
        );
    });

    match result {
        Ok(outcome) => {
            if !outcome.complete {
                let stopped = stop_flag.load(Ordering::Relaxed);
                let (phase, message) = if req.passive {
                    let message = if stopped {
                        if outcome.eapol_frames > 0 {
                            format!(
                                "Capture stopped after {} EAPOL frame(s). Handshake incomplete (seen: {}).",
                                outcome.eapol_frames,
                                format_messages(&outcome.messages_seen)
                            )
                        } else {
                            "Capture stopped. No EAPOL frames were captured.".to_string()
                        }
                    } else {
                        format!(
                            "Capture ended without a complete 4-way handshake ({} EAPOL frame(s)).",
                            outcome.eapol_frames
                        )
                    };
                    ("stopped", message)
                } else if stopped {
                    let message = if outcome.eapol_frames > 0 {
                        format!(
                            "Stopped after {} attempt(s) — {} EAPOL frame(s) captured. Handshake incomplete (seen: {}). Partial capture: {}",
                            outcome.attempts,
                            outcome.eapol_frames,
                            format_messages(&outcome.messages_seen),
                            outcome
                                .pcap_path
                                .clone()
                                .unwrap_or_else(|| "(not saved)".into())
                        )
                    } else {
                        format!(
                            "Stopped after {} attempt(s). No EAPOL frames were captured.",
                            outcome.attempts
                        )
                    };
                    ("stopped", message)
                } else {
                    (
                        "error",
                        format!(
                            "Gave up after {} attempt(s) without a complete 4-way handshake (seen: {}, EAPOL frames: {}).",
                            outcome.attempts,
                            format_messages(&outcome.messages_seen),
                            outcome.eapol_frames
                        ),
                    )
                };

                emit_status(
                    &app_handle,
                    CaptureOperationStatus {
                        phase: phase.into(),
                        message,
                        progress: 0.0,
                        bssid: req.target_bssid_str.clone(),
                        pcap_path: outcome.pcap_path.clone(),
                        attempt: Some(outcome.attempts),
                        messages_seen: outcome.messages_seen.clone(),
                        eapol_frames: Some(outcome.eapol_frames),
                        clients: outcome.clients.clone(),
                        pmkid: outcome.pmkid.clone(),
                        engine: Some(engine.into()),
                        hash_file: None,
                    },
                );
            }
        }
        Err(e) => {
            emit_status(
                &app_handle,
                CaptureOperationStatus {
                    phase: "error".into(),
                    message: format!("{}", e),
                    progress: 0.0,
                    bssid: req.target_bssid_str.clone(),
                    pcap_path: None,
                    attempt: Some(0),
                    messages_seen: Vec::new(),
                    eapol_frames: Some(0),
                    clients: Vec::new(),
                    pmkid: None,
                    engine: Some(engine.into()),
                    hash_file: None,
                },
            );
        }
    }

    restore_channel_lock(&caption_state, prev_lock);
}

// ─────────────────────────────────────────────────
// External engine worker (hcxdumptool / bettercap)
// ─────────────────────────────────────────────────

/// Resumes the beacon sniffer when the external-audit worker exits (including
/// panics/early returns), mirroring the pre-audit capture state.
struct PauseResumeGuard {
    paused: Option<PausedCapture>,
    cap_state: Arc<Mutex<Option<CaptureHandle>>>,
    app: EventSink,
}

impl Drop for PauseResumeGuard {
    fn drop(&mut self) {
        if let Some(paused) = self.paused.take() {
            match capture_commands::resume_capture_session(
                paused,
                Arc::clone(&self.cap_state),
                self.app.clone(),
            ) {
                Ok(_) => info!("Resumed beacon capture after external audit session."),
                Err(e) => warn!(
                    "Could not resume beacon capture after external audit: {}",
                    e
                ),
            }
        }
    }
}

fn run_external_worker(
    req: SessionRequest,
    stop_flag: Arc<AtomicBool>,
    app_handle: EventSink,
    cap_state_arc: Arc<Mutex<Option<CaptureHandle>>>,
) {
    let engine = req.resolved_engine;
    let engine_label = engine.label();

    // 1. Pause any beacon sniffer on the same interface (hcxdumptool requires
    // exclusive interface ownership).
    let paused = capture_commands::pause_capture_for_external(&cap_state_arc, &req.interface);
    let _pause_guard = PauseResumeGuard {
        paused,
        cap_state: Arc::clone(&cap_state_arc),
        app: app_handle.clone(),
    };

    // 2. Hand monitor-mode interfaces back to managed mode for the external tool.
    let mut handover = external_audit::prepare_interface_for_external(&req.interface);

    emit_status(
        &app_handle,
        CaptureOperationStatus {
            phase: "setup".into(),
            message: format!(
                "Handing {} to {} & arming {}…",
                req.interface,
                engine_label,
                if req.passive {
                    "passive listen"
                } else {
                    "auto-retry handshake capture"
                }
            ),
            progress: 0.15,
            bssid: req.target_bssid_str.clone(),
            pcap_path: Some(req.pcap_path.clone()),
            attempt: Some(0),
            messages_seen: Vec::new(),
            eapol_frames: Some(0),
            clients: req.initial_clients.iter().map(audit::format_mac).collect(),
            pmkid: None,
            engine: Some(engine.as_str().into()),
            hash_file: if engine.is_external() {
                Some(req.hash_path.clone())
            } else {
                None
            },
        },
    );

    if stop_flag.load(Ordering::Relaxed) {
        handover.restore_now();
        emit_status(
            &app_handle,
            CaptureOperationStatus {
                phase: "stopped".into(),
                message: "Capture stopped before start.".into(),
                progress: 0.0,
                bssid: req.target_bssid_str.clone(),
                pcap_path: None,
                attempt: Some(0),
                messages_seen: Vec::new(),
                eapol_frames: Some(0),
                clients: Vec::new(),
                pmkid: None,
                engine: Some(engine.as_str().into()),
                hash_file: None,
            },
        );
        return;
    }

    let mut ext_cfg = ExternalSessionConfig::new(
        engine,
        req.interface.clone(),
        req.pcap_path.clone(),
        req.hash_path.clone(),
    );
    ext_cfg.channel = req.target_channel;
    ext_cfg.frequency_mhz = req.frequency_mhz;
    ext_cfg.target_bssid_hex = req.target_bssid_hex();
    ext_cfg.target_bssid_display = req.target_bssid_str.clone();
    ext_cfg.target_essid_hex = req.target_essid_hex.clone();
    ext_cfg.passive = req.passive;
    ext_cfg.deauth_interval = std::time::Duration::from_millis(req.listen_window_ms.max(2000));
    if engine == ResolvedEngine::Hcxdumptool && !req.passive {
        // Active one-click capture: split hcxdumptool into wifite-style retry
        // cycles so it keeps sending deauth/association rounds instead of
        // sitting on its watchdog after one ineffective burst. Auto mode runs a
        // few hcxdumptool cycles and then falls back to the native retry loop.
        ext_cfg.cycle_timeout = Some(Duration::from_millis(req.listen_window_ms.max(6000)));
        ext_cfg.retry_delay = Duration::from_millis(req.retry_ms.clamp(150, 5000));
        ext_cfg.max_attempts = req.max_attempts.or(if req.requested_engine == AuditEngine::Auto {
            Some(3)
        } else {
            None
        });
    }

    let handle_cb = app_handle.clone();
    let bssid_cb = req.target_bssid_str.clone();
    let path_cb = req.pcap_path.clone();
    let hash_cb = Some(req.hash_path.clone());
    let engine_cb = engine.as_str().to_string();

    let result = external_audit::run_external_session(&ext_cfg, Arc::clone(&stop_flag), move |p| {
        emit_status(
            &handle_cb,
            status_from_external_progress(
                p,
                bssid_cb.clone(),
                Some(path_cb.clone()),
                &engine_cb,
                hash_cb.clone(),
            ),
        );
    });

    // 3. Restore the interface mode (monitor) before any fallback / resume.
    handover.restore_now();

    match result {
        Ok(outcome) => {
            if outcome.complete {
                let has_handshake = outcome
                    .hashes
                    .iter()
                    .any(|h| h.kind == "handshake" && h.complete);
                let pcap_path = outcome
                    .pcap_path
                    .clone()
                    .unwrap_or_else(|| req.pcap_path.clone());
                let hash_file = outcome
                    .hash_file
                    .clone()
                    .unwrap_or_else(|| req.hash_path.clone());
                let message = if has_handshake {
                    format!(
                        "WPA 4-way handshake captured by {} ({}) — raw capture: {} · hash: {}",
                        engine_label,
                        format_messages(&outcome.messages_seen),
                        pcap_path,
                        hash_file
                    )
                } else if let Some(pmkid) = &outcome.pmkid {
                    format!(
                        "PMKID captured by {} ({}) — hash saved to {} · raw capture: {}",
                        engine_label,
                        &pmkid[..pmkid.len().min(16)],
                        hash_file,
                        pcap_path
                    )
                } else {
                    format!(
                        "Crackable target hash captured by {} — hash saved to {}",
                        engine_label, hash_file
                    )
                };

                emit_status(
                    &app_handle,
                    CaptureOperationStatus {
                        phase: "complete".into(),
                        message,
                        progress: 1.0,
                        bssid: req.target_bssid_str.clone(),
                        pcap_path: outcome.pcap_path.clone(),
                        attempt: Some(outcome.attempts),
                        messages_seen: outcome.messages_seen.clone(),
                        eapol_frames: Some(0),
                        clients: Vec::new(),
                        pmkid: outcome.pmkid.clone(),
                        engine: Some(engine.as_str().into()),
                        hash_file: outcome.hash_file.clone(),
                    },
                );
                return;
            }

            if outcome.stopped || stop_flag.load(Ordering::Relaxed) {
                let message = if let Some(path) = &outcome.pcap_path {
                    format!(
                        "Stopped {} after {:.1}s. Partial capture: {} (no complete target handshake/PMKID validated).",
                        engine_label,
                        outcome.elapsed.as_secs_f32(),
                        path
                    )
                } else {
                    format!(
                        "Stopped {} after {:.1}s. No EAPOL/handshake data captured.",
                        engine_label,
                        outcome.elapsed.as_secs_f32()
                    )
                };
                emit_status(
                    &app_handle,
                    CaptureOperationStatus {
                        phase: "stopped".into(),
                        message,
                        progress: 0.0,
                        bssid: req.target_bssid_str.clone(),
                        pcap_path: outcome.pcap_path.clone(),
                        attempt: Some(outcome.attempts),
                        messages_seen: outcome.messages_seen.clone(),
                        eapol_frames: Some(0),
                        clients: Vec::new(),
                        pmkid: outcome.pmkid.clone(),
                        engine: Some(engine.as_str().into()),
                        hash_file: outcome.hash_file.clone(),
                    },
                );
                return;
            }

            let err_msg = outcome.error.clone().unwrap_or_else(|| {
                format!(
                    "{} ended without a crackable handshake or PMKID.",
                    engine_label
                )
            });
            if req.requested_engine == AuditEngine::Auto
                && req.resolved_engine == ResolvedEngine::Hcxdumptool
                && !stop_flag.load(Ordering::Relaxed)
            {
                warn!(
                    "hcxdumptool failed ({}); falling back to native Rust engine.",
                    err_msg
                );
                emit_status(
                    &app_handle,
                    CaptureOperationStatus {
                        phase: "setup".into(),
                        message: format!(
                            "hcxdumptool failed ({}). Falling back to native Rust engine…",
                            err_msg
                        ),
                        progress: 0.15,
                        bssid: req.target_bssid_str.clone(),
                        pcap_path: Some(req.pcap_path.clone()),
                        attempt: Some(0),
                        messages_seen: Vec::new(),
                        eapol_frames: Some(0),
                        clients: Vec::new(),
                        pmkid: None,
                        engine: Some("native".into()),
                        hash_file: None,
                    },
                );
                run_native_worker(req, stop_flag, app_handle, cap_state_arc);
                return;
            }

            emit_status(
                &app_handle,
                CaptureOperationStatus {
                    phase: "error".into(),
                    message: format!("{} failed: {}", engine_label, err_msg),
                    progress: 0.0,
                    bssid: req.target_bssid_str.clone(),
                    pcap_path: outcome.pcap_path.clone(),
                    attempt: Some(outcome.attempts),
                    messages_seen: outcome.messages_seen.clone(),
                    eapol_frames: Some(0),
                    clients: Vec::new(),
                    pmkid: outcome.pmkid.clone(),
                    engine: Some(engine.as_str().into()),
                    hash_file: outcome.hash_file.clone(),
                },
            );
        }
        Err(e) => {
            if req.requested_engine == AuditEngine::Auto
                && req.resolved_engine == ResolvedEngine::Hcxdumptool
                && !stop_flag.load(Ordering::Relaxed)
            {
                warn!(
                    "hcxdumptool failed to start ({}); falling back to native Rust engine.",
                    e
                );
                emit_status(
                    &app_handle,
                    CaptureOperationStatus {
                        phase: "setup".into(),
                        message: format!(
                            "hcxdumptool failed to start ({}). Falling back to native Rust engine…",
                            e
                        ),
                        progress: 0.15,
                        bssid: req.target_bssid_str.clone(),
                        pcap_path: Some(req.pcap_path.clone()),
                        attempt: Some(0),
                        messages_seen: Vec::new(),
                        eapol_frames: Some(0),
                        clients: Vec::new(),
                        pmkid: None,
                        engine: Some("native".into()),
                        hash_file: None,
                    },
                );
                run_native_worker(req, stop_flag, app_handle, cap_state_arc);
                return;
            }
            emit_status(
                &app_handle,
                CaptureOperationStatus {
                    phase: "error".into(),
                    message: format!("{} failed: {}", engine_label, e),
                    progress: 0.0,
                    bssid: req.target_bssid_str.clone(),
                    pcap_path: None,
                    attempt: Some(0),
                    messages_seen: Vec::new(),
                    eapol_frames: Some(0),
                    clients: Vec::new(),
                    pmkid: None,
                    engine: Some(engine.as_str().into()),
                    hash_file: None,
                },
            );
        }
    }
}

fn run_session_worker(
    req: SessionRequest,
    stop_flag: Arc<AtomicBool>,
    app_handle: EventSink,
    cap_state_arc: Arc<Mutex<Option<CaptureHandle>>>,
) {
    if req.resolved_engine.is_external() {
        run_external_worker(req, stop_flag, app_handle, cap_state_arc);
    } else {
        run_native_worker(req, stop_flag, app_handle, cap_state_arc);
    }
}

// ─────────────────────────────────────────────────
// Commands
// ─────────────────────────────────────────────────

/// Send deauthentication frames targeting a specific BSSID (broadcast or a specific client).
#[tauri::command]
pub async fn send_deauth(
    interface_name: String,
    bssid: String,
    count: Option<u32>,
    channel: Option<u16>,
    client_mac: Option<String>,
) -> Result<DeauthResult, AetherError> {
    info!(
        "[cmd] send_deauth: interface={}, bssid={}, count={:?}, channel={:?}, client={:?}",
        interface_name, bssid, count, channel, client_mac
    );

    let mac_bytes = parse_mac(&bssid)?;
    let client_bytes = match client_mac {
        Some(ref s) if !s.trim().is_empty() => Some(parse_mac(s)?),
        _ => None,
    };
    let send_count = count.unwrap_or(DEFAULT_DEAUTH_COUNT).clamp(1, 100);

    tokio::task::spawn_blocking(move || {
        if let Some(ch) = channel.filter(|&c| c > 0) {
            let _ = packet_sniffer::tune_channel(&interface_name, ch);
        }

        let mut injector = DeauthInjector::open(&interface_name)?;

        for i in 0..send_count {
            let reason = if i % 2 == 1 { 1 } else { 7 };
            match client_bytes {
                Some(ref client) => injector.send_deauth(client, &mac_bytes, reason),
                None => injector.send_broadcast_deauth(&mac_bytes, reason),
            }
            .map_err(|e| {
                AetherError::CaptureError(format!(
                    "Deauth injection failed on packet {}/{}: {}",
                    i + 1,
                    send_count,
                    e
                ))
            })?;
            if i + 1 < send_count {
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
        }

        let target_desc = match client_bytes {
            Some(ref c) => format!(
                "Transmitted {} targeted deauth frames ({} → {})",
                send_count,
                bssid,
                audit::format_mac(c)
            ),
            None => format!(
                "Transmitted {} broadcast deauth frames targeting {}",
                send_count, bssid
            ),
        };

        Ok(DeauthResult {
            success: true,
            message: target_desc,
            bssid,
            packets_sent: send_count,
        })
    })
    .await
    .map_err(|e| AetherError::CaptureError(format!("Background task error: {}", e)))?
}

/// Core EAPOL passive capture launcher callable from both Tauri and web server.
#[allow(clippy::too_many_arguments)]
pub async fn start_eapol_capture_impl(
    interface_name: String,
    output_path: Option<String>,
    bssid: Option<String>,
    channel: Option<u16>,
    engine: Option<String>,
    frequency_mhz: Option<u16>,
    ssid: Option<String>,
    state: &EapolCaptureState,
    capture_state: &CaptureState,
    app_handle: EventSink,
) -> Result<HandshakeResult, AetherError> {
    info!(
        "[cmd] start_eapol_capture: interface={}, bssid={:?}, channel={:?}, engine={:?}",
        interface_name, bssid, channel, engine
    );

    let state_arc = Arc::clone(&state.0);
    let mut guard = state_arc
        .lock()
        .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;

    if guard.is_some() {
        return Err(AetherError::CaptureAlreadyRunning("EAPOL capture".into()));
    }

    let target_mac = match bssid.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => Some(parse_mac(s)?),
        _ => None,
    };
    let target_bssid_str = target_mac.map(|m| audit::format_mac(&m));
    let target_channel = channel.filter(|&c| c > 0);
    let (requested_engine, resolved_engine) = select_engine(engine.as_deref())?;
    let (pcap_path, hash_path) = resolve_capture_paths(output_path, target_mac, resolved_engine);
    let engine_label = resolved_engine.label();

    if let Some(parent) = Path::new(&pcap_path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok();
        }
    }

    let req = SessionRequest {
        interface: interface_name.trim().to_string(),
        target_mac,
        target_bssid_str: target_bssid_str.clone(),
        target_essid_hex: ssid.as_deref().and_then(encode_essid_hex),
        target_channel,
        frequency_mhz,
        pcap_path: pcap_path.clone(),
        hash_path: hash_path.clone(),
        passive: true,
        deauth_count: 0,
        listen_window_ms: DEFAULT_LISTEN_WINDOW_MS,
        retry_ms: DEFAULT_RETRY_DELAY_MS,
        initial_clients: Vec::new(),
        max_attempts: None,
        requested_engine,
        resolved_engine,
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&stop_flag);
    let handle = app_handle.clone();
    let cap_state_arc = Arc::clone(&capture_state.0);
    let session_guard = EapolSessionGuard {
        state: Arc::clone(&state_arc),
        token: Arc::clone(&stop_flag),
    };

    *guard = Some(stop_flag);
    drop(guard);

    std::thread::spawn(move || {
        let _guard = session_guard;
        run_session_worker(req, flag_clone, handle, cap_state_arc);
    });

    Ok(HandshakeResult {
        success: true,
        message: format!(
            "Passive EAPOL capture started via {}. Listening until handshake or Stop. Saving to {}",
            engine_label, pcap_path
        ),
        pcap_path: Some(pcap_path),
        engine: Some(resolved_engine.as_str().into()),
        hash_file: resolved_engine.is_external().then(|| hash_path.clone()),
    })
}

/// Start a passive EAPOL (WPA handshake) capture session that runs until a
/// complete handshake is captured or the user stops it.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn start_eapol_capture(
    interface_name: String,
    output_path: Option<String>,
    bssid: Option<String>,
    channel: Option<u16>,
    engine: Option<String>,
    frequency_mhz: Option<u16>,
    ssid: Option<String>,
    state: tauri::State<'_, EapolCaptureState>,
    capture_state: tauri::State<'_, CaptureState>,
    app_handle: tauri::AppHandle,
) -> Result<HandshakeResult, AetherError> {
    start_eapol_capture_impl(
        interface_name,
        output_path,
        bssid,
        channel,
        engine,
        frequency_mhz,
        ssid,
        state.inner(),
        capture_state.inner(),
        EventSink::from_tauri(app_handle),
    )
    .await
}

/// Core stop handler for active EAPOL capture.
pub async fn stop_eapol_capture_impl(
    state: &EapolCaptureState,
) -> Result<HandshakeResult, AetherError> {
    info!("[cmd] stop_eapol_capture");

    let guard = state
        .0
        .lock()
        .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;

    // Keep the active slot populated until the worker actually exits (the
    // RAII guard clears it), so a new session cannot race the old hcxdumptool
    // process for exclusive interface ownership while it shuts down.
    match guard.as_ref() {
        Some(flag) => {
            flag.store(true, Ordering::SeqCst);
            Ok(HandshakeResult {
                success: true,
                message: "Stopping EAPOL capture...".into(),
                pcap_path: None,
                engine: None,
                hash_file: None,
            })
        }
        None => Ok(HandshakeResult {
            success: true,
            message: "No EAPOL capture was running.".into(),
            pcap_path: None,
            engine: None,
            hash_file: None,
        }),
    }
}

/// Stop the active EAPOL capture session.
#[tauri::command]
pub async fn stop_eapol_capture(
    state: tauri::State<'_, EapolCaptureState>,
) -> Result<HandshakeResult, AetherError> {
    stop_eapol_capture_impl(state.inner()).await
}

/// Core one-click handshake capture launcher callable from both Tauri and web server.
#[allow(clippy::too_many_arguments)]
pub async fn one_click_capture_impl(
    interface_name: String,
    bssid: String,
    deauth_count: Option<u32>,
    channel: Option<u16>,
    output_path: Option<String>,
    clients: Option<Vec<String>>,
    listen_window_secs: Option<u64>,
    retry_delay_ms: Option<u64>,
    max_attempts: Option<u32>,
    engine: Option<String>,
    frequency_mhz: Option<u16>,
    ssid: Option<String>,
    state: &EapolCaptureState,
    capture_state: &CaptureState,
    app_handle: EventSink,
) -> Result<HandshakeResult, AetherError> {
    info!(
        "[cmd] one_click_capture: interface={}, bssid={}, channel={:?}, engine={:?}",
        interface_name, bssid, channel, engine
    );

    let mac_bytes = parse_mac(&bssid)?;
    let count = deauth_count.unwrap_or(DEFAULT_DEAUTH_COUNT).clamp(1, 50);
    let listen_window_ms = listen_window_secs
        .unwrap_or(DEFAULT_LISTEN_WINDOW_MS / 1000)
        .clamp(1, 30)
        * 1000;
    let retry_ms = retry_delay_ms
        .unwrap_or(DEFAULT_RETRY_DELAY_MS)
        .clamp(50, 5000);
    let max_attempts = max_attempts.filter(|&n| n > 0);

    let initial_clients: Vec<[u8; 6]> = clients
        .unwrap_or_default()
        .iter()
        .filter_map(|mac| match parse_mac(mac) {
            Ok(parsed) => Some(parsed),
            Err(_) => {
                warn!("Ignoring invalid client MAC hint: '{}'", mac);
                None
            }
        })
        .collect();

    let (requested_engine, resolved_engine) = select_engine(engine.as_deref())?;
    let (pcap_path, hash_path) =
        resolve_capture_paths(output_path, Some(mac_bytes), resolved_engine);
    let engine_label = resolved_engine.label();

    if let Some(parent) = Path::new(&pcap_path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok();
        }
    }

    let state_arc = Arc::clone(&state.0);
    let mut guard = state_arc
        .lock()
        .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;

    if guard.is_some() {
        return Err(AetherError::CaptureAlreadyRunning("EAPOL capture".into()));
    }

    let target_bssid_str = audit::format_mac(&mac_bytes);
    let target_channel = channel.filter(|&c| c > 0);

    let req = SessionRequest {
        interface: interface_name.trim().to_string(),
        target_mac: Some(mac_bytes),
        target_bssid_str: Some(target_bssid_str.clone()),
        target_essid_hex: ssid.as_deref().and_then(encode_essid_hex),
        target_channel,
        frequency_mhz,
        pcap_path: pcap_path.clone(),
        hash_path: hash_path.clone(),
        passive: false,
        deauth_count: count,
        listen_window_ms,
        retry_ms,
        initial_clients,
        max_attempts,
        requested_engine,
        resolved_engine,
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&stop_flag);
    let handle = app_handle.clone();
    let cap_state_arc = Arc::clone(&capture_state.0);
    let session_guard = EapolSessionGuard {
        state: Arc::clone(&state_arc),
        token: Arc::clone(&stop_flag),
    };

    *guard = Some(stop_flag);
    drop(guard);

    std::thread::spawn(move || {
        let _guard = session_guard;
        run_session_worker(req, flag_clone, handle, cap_state_arc);
    });

    Ok(HandshakeResult {
        success: true,
        message: format!(
            "Auto-retry handshake capture initiated against {} via {}. It will keep capturing until a 4-way handshake/PMKID is captured or you press Stop. Saving to {}",
            bssid, engine_label, pcap_path
        ),
        pcap_path: Some(pcap_path),
        engine: Some(resolved_engine.as_str().into()),
        hash_file: resolved_engine
            .is_external()
            .then(|| hash_path.clone()),
    })
}

/// Execute an automated "one-click" handshake capture sequence.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn one_click_capture(
    interface_name: String,
    bssid: String,
    deauth_count: Option<u32>,
    channel: Option<u16>,
    output_path: Option<String>,
    clients: Option<Vec<String>>,
    listen_window_secs: Option<u64>,
    retry_delay_ms: Option<u64>,
    max_attempts: Option<u32>,
    engine: Option<String>,
    frequency_mhz: Option<u16>,
    ssid: Option<String>,
    state: tauri::State<'_, EapolCaptureState>,
    capture_state: tauri::State<'_, CaptureState>,
    app_handle: tauri::AppHandle,
) -> Result<HandshakeResult, AetherError> {
    one_click_capture_impl(
        interface_name,
        bssid,
        deauth_count,
        channel,
        output_path,
        clients,
        listen_window_secs,
        retry_delay_ms,
        max_attempts,
        engine,
        frequency_mhz,
        ssid,
        state.inner(),
        capture_state.inner(),
        EventSink::from_tauri(app_handle),
    )
    .await
}

/// Enumerate saved `.pcap` / `.pcapng` handshake captures on disk.
#[tauri::command]
pub async fn list_captured_pcaps() -> Result<Vec<CapturedPcapInfo>, AetherError> {
    tokio::task::spawn_blocking(|| {
        let mut results: Vec<CapturedPcapInfo> = Vec::new();
        let resolved_dir = resolve_captures_dir();
        let resolved_str = resolved_dir.to_string_lossy().to_string();
        let search_dirs: Vec<&str> = vec![
            resolved_str.as_str(),
            "./captures",
            "../captures",
            "./src-tauri/captures",
        ];
        let mut seen_canonical = std::collections::HashSet::new();

        for dir in search_dirs {
            let dir_path = Path::new(dir);
            let Ok(entries) = std::fs::read_dir(dir_path) else {
                continue;
            };

            for entry in entries.flatten() {
                let path = entry.path();
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ext != "pcap" && ext != "pcapng" {
                    continue;
                }

                let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if !seen_canonical.insert(canonical.clone()) {
                    continue;
                }

                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }

                let filename = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("capture.pcap")
                    .to_string();

                let modified_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);

                let canonical_str = canonical.to_string_lossy().to_string();
                let hash_path = crack::hash_file_for_capture(&canonical_str);
                let hash_file = Path::new(&hash_path).is_file().then_some(hash_path.clone());
                let cracked_path = crack::cracked_file_for_hash(&hash_path);
                let cracked_file = std::fs::metadata(&cracked_path)
                    .map(|m| m.is_file() && m.len() > 0)
                    .unwrap_or(false)
                    .then_some(cracked_path);

                results.push(CapturedPcapInfo {
                    bssid: parse_bssid_from_filename(&filename),
                    filename,
                    path: canonical_str,
                    size_bytes: meta.len(),
                    modified_ms,
                    hash_file,
                    cracked_file,
                });
            }
        }

        results.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms));
        Ok(results)
    })
    .await
    .map_err(|e| AetherError::CaptureError(format!("Background task error: {}", e)))?
}

/// Known wireless audit tools spawned by Aether (possibly wrapped in `stdbuf`).
const AUDIT_TOOL_NAMES: &[&str] = &[
    "hcxdumptool",
    "airodump-ng",
    "aireplay-ng",
    "reaver",
    "bully",
    "packetforge-ng",
    "aircrack-ng",
    "wash",
];

/// Pure matcher for a stale audit child process: true when the command line
/// or working directory points at Aether's captures/audit work directories.
fn audit_tool_leftover_match(
    args: &[String],
    cwd: &str,
    captures_dir: &str,
) -> Option<String> {
    if args.is_empty() {
        return None;
    }
    let base_name = |s: &str| {
        Path::new(s)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string()
    };
    let first = base_name(&args[0]);
    let tool = if AUDIT_TOOL_NAMES.contains(&first.as_str()) {
        first
    } else if first == "stdbuf" {
        args.iter()
            .skip(1)
            .map(|a| base_name(a))
            .find(|name| AUDIT_TOOL_NAMES.contains(&name.as_str()))?
    } else {
        return None;
    };
    let joined = args.join(" ");
    let ours = (!captures_dir.is_empty() && joined.contains(captures_dir))
        || joined.contains("aether-audit")
        || joined.contains("aether_pwnagotchi_")
        || joined.contains("aether_pmkid_")
        || joined.contains("aether_wep_")
        || joined.contains("aether_wps_")
        || (!captures_dir.is_empty() && cwd.contains(captures_dir));
    if !ours {
        return None;
    }
    let snippet: String = joined.chars().take(180).collect();
    Some(format!("{} ({})", tool, snippet))
}

fn process_matches_audit_leftover(pid: u32, captures_dir: &str) -> Option<String> {
    if pid <= 1 {
        return None;
    }
    let proc_dir = format!("/proc/{}", pid);
    let raw = std::fs::read(format!("{}/cmdline", proc_dir)).ok()?;
    if raw.is_empty() {
        return None;
    }
    let args: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).to_string())
        .collect();
    let cwd = std::fs::read_link(format!("{}/cwd", proc_dir))
        .ok()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    audit_tool_leftover_match(&args, &cwd, captures_dir)
}

/// Kill stale audit subprocesses left behind by a previous crashed/restarted
/// app instance (e.g. an orphaned `hcxdumptool` still holding the adapter).
/// Only processes whose argv/cwd reference Aether's capture work directories
/// are touched, so unrelated user tools are never affected.
pub fn cleanup_orphaned_audit_tools() -> Vec<String> {
    let captures_dir = resolve_captures_dir();
    let captures_str = captures_dir.to_string_lossy().to_string();
    let self_pid = std::process::id();
    let mut killed: Vec<String> = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return killed;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let Some(desc) = process_matches_audit_leftover(pid, &captures_str) else {
            continue;
        };
        #[cfg(unix)]
        unsafe {
            if libc::kill(pid as i32, libc::SIGTERM) != 0 {
                continue;
            }
            // Give the tool a brief moment to release the interface, then
            // force-kill if it is still alive.
            std::thread::sleep(Duration::from_millis(150));
            if Path::new(&format!("/proc/{}", pid)).exists() {
                libc::kill(pid as i32, libc::SIGKILL);
            }
            killed.push(format!("pid {} {}", pid, desc));
        }
        #[cfg(not(unix))]
        {
            let _ = desc;
        }
    }
    killed
}

/// Cancel active audit captures/modes held in backend states (best effort).
pub fn cleanup_states(
    eapol_state: &EapolCaptureState,
    automation_state: &AuditAutomationState,
    pwnagotchi_state: &PwnagotchiState,
) {
    if let Ok(mut guard) = eapol_state.0.lock() {
        if let Some(flag) = guard.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }
    if let Ok(mut guard) = automation_state.0.lock() {
        if let Some(flag) = guard.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }
    if let Ok(mut guard) = pwnagotchi_state.0.lock() {
        if let Some(flag) = guard.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

/// Cancel active audit captures/modes during app shutdown (best effort).
pub fn cleanup_on_exit(app_handle: &tauri::AppHandle) {
    if let (Some(eapol), Some(auto), Some(pwn)) = (
        app_handle.try_state::<EapolCaptureState>(),
        app_handle.try_state::<AuditAutomationState>(),
        app_handle.try_state::<PwnagotchiState>(),
    ) {
        cleanup_states(eapol.inner(), auto.inner(), pwn.inner());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftover_matcher_only_matches_aether_audit_processes() {
        let args = vec![
            "hcxdumptool".to_string(),
            "-w".to_string(),
            "/home/user/app/captures/aether_pmkid_AABB_1.pcapng".to_string(),
            "-i".to_string(),
            "wlan0".to_string(),
        ];
        assert!(audit_tool_leftover_match(&args, "/home/user", "/home/user/app/captures").is_some());
        // Same tool writing somewhere else must not be touched.
        let other = vec![
            "hcxdumptool".to_string(),
            "-w".to_string(),
            "/tmp/other/capture.pcapng".to_string(),
        ];
        assert!(audit_tool_leftover_match(&other, "/tmp", "/home/user/app/captures").is_none());
        // stdbuf-wrapped reaver launched with cwd inside captures workdir.
        let wrapped = vec![
            "stdbuf".to_string(),
            "-oL".to_string(),
            "-eL".to_string(),
            "reaver".to_string(),
            "--interface".to_string(),
            "wlan0".to_string(),
        ];
        assert!(audit_tool_leftover_match(&wrapped, "/home/user/app/captures/aether_wps_x", "/home/user/app/captures").is_some());
        assert!(audit_tool_leftover_match(&wrapped, "/home/user", "/home/user/app/captures").is_none());
    }
}
