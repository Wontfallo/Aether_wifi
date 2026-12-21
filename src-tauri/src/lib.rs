//! Aether-Core — the privileged Rust backend for the Aether WiFi analyzer.
//!
//! This crate powers the Tauri desktop application, handling:
//! - Network interface discovery and enumeration
//! - Wireless adapter mode management (Managed <-> Monitor)
//! - Raw 802.11 packet capture (Beacon frame parsing, RSSI extraction)
//! - Deauthentication frame injection and EAPOL handshake capture
//! - Real-time event streaming to the React frontend
//!
//! # Architecture
//!
//! ```text
//! +---------------------------------------------+
//! |  React Frontend (Aether-UI)                 |
//! |  +- invoke('list_interfaces')               |
//! |  +- invoke('start_capture', {...})           |
//! |  +- invoke('send_deauth', {...})             |
//! |  +- invoke('one_click_capture', {...})       |
//! |  +- listen('beacon-frame', callback)         |
//! |  +- listen('eapol-status', callback)         |
//! +---------------------------------------------+
//! |  Tauri IPC Bridge (commands/)               |
//! |  +-- network_commands  (scan, mode toggle)  |
//! |  +-- capture_commands  (start/stop sniffer) |
//! |  +-- audit_commands    (deauth, EAPOL)      |
//! +---------------------------------------------+
//! |  Business Logic (network/)                  |
//! |  +-- InterfaceScanner  (iw dev / ip link)   |
//! |  +-- ModeController    (iw set type)        |
//! |  +-- PacketSniffer     (pcap + 802.11)      |
//! |  +-- Audit             (deauth + EAPOL)     |
//! +---------------------------------------------+
//! |  Linux Kernel (nl80211 / wireless stack)    |
//! +---------------------------------------------+
//! ```

pub mod commands;
pub mod deck_summary;
pub mod error;
pub mod network;
pub mod runtime;
pub mod web_server;

use commands::{audit_commands, capture_commands, crack_commands, network_commands};
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Initialize env_logger for structured log output in development
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();

    log::info!("Aether-Core v{} starting...", env!("CARGO_PKG_VERSION"));

    // Clean up orphaned audit subprocesses (hcxdumptool/aireplay/reaver/...)
    // left behind by a previous crashed or hot-reloaded app instance so they
    // can never keep holding the wireless adapter.
    let cleaned = audit_commands::cleanup_orphaned_audit_tools();
    if !cleaned.is_empty() {
        log::warn!(
            "Cleaned up {} stale audit tool process(es): {}",
            cleaned.len(),
            cleaned.join("; ")
        );
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        // Managed state: tracks the active packet capture session
        .manage(capture_commands::CaptureState::new())
        // Managed state: tracks the active EAPOL handshake capture
        .manage(audit_commands::EapolCaptureState::new())
        // Managed state: tracks the wifite-style automated audit session
        .manage(audit_commands::AuditAutomationState::new())
        // Managed state: tracks the Pwnagotchi continuous collection session
        .manage(audit_commands::PwnagotchiState::new())
        // Managed state: tracks the active hashcat post-processing session
        .manage(crack_commands::HashcatState::new())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                let app = window.app_handle();
                capture_commands::cleanup_on_exit(app);
                audit_commands::cleanup_on_exit(app);
                crack_commands::cleanup_on_exit(app);
            }
        })
        .invoke_handler(tauri::generate_handler![
            deck_summary::publish_channel_summary,
            // Network interface management & environment
            network_commands::list_interfaces,
            network_commands::list_wireless_interfaces,
            network_commands::get_interface,
            network_commands::get_environment_info,
            network_commands::toggle_interface_mode,
            network_commands::set_interface_mode,
            // Packet capture & channel control
            capture_commands::start_capture,
            capture_commands::stop_capture,
            capture_commands::capture_status,
            capture_commands::set_channel_lock,
            // Offensive audit suite
            audit_commands::send_deauth,
            audit_commands::start_eapol_capture,
            audit_commands::stop_eapol_capture,
            audit_commands::one_click_capture,
            audit_commands::list_captured_pcaps,
            audit_commands::get_attack_catalog,
            audit_commands::plan_audit_attacks,
            audit_commands::start_audit_automation,
            audit_commands::stop_audit_automation,
            audit_commands::start_pwnagotchi,
            audit_commands::stop_pwnagotchi,
            // Loot Chest: hash extraction + hashcat post-processing
            crack_commands::get_crack_environment,
            crack_commands::extract_hash_file,
            crack_commands::start_hashcat_crack,
            crack_commands::stop_hashcat_crack,
            crack_commands::read_cracked_result,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Aether application");
}
