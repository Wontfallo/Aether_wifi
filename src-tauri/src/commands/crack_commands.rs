//! Tauri IPC command handlers for post-processing loot: extracting hashcat
//! mode-22000 hashes from captures and running hashcat automation (e.g. RTX
//! 4090 GPU cracking) with live JSON status events.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use log::{info, warn};
use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::error::AetherError;
use crate::network::crack::{self, CrackEnvironment, CrackedEntry};
use crate::network::external_audit::{self, WpaHashLine};
use crate::runtime::EventSink;

// ─────────────────────────────────────────────────
// Types
// ─────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashExtractionResult {
    pub hash_file: String,
    pub hashes: Vec<WpaHashLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashcatResult {
    pub success: bool,
    pub message: String,
    pub hash_file: Option<String>,
    pub cracked_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashcatDeviceEvent {
    pub device_id: u32,
    pub name: String,
    pub kind: String,
    pub speed_hps: u64,
    pub temp_c: Option<i32>,
    pub util_pct: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashcatStatusEvent {
    pub running: bool,
    pub hash_file: String,
    pub wordlist: Option<String>,
    pub cracked_file: Option<String>,
    /// starting | running | cracked | exhausted | stopped | error
    pub phase: String,
    pub message: String,
    pub progress: f32,
    pub status_code: Option<i32>,
    pub recovered: Option<u32>,
    pub total_hashes: Option<u32>,
    pub speed_hps: Option<u64>,
    pub eta_secs: Option<u64>,
    pub time_running: Option<u64>,
    pub devices: Vec<HashcatDeviceEvent>,
    pub cracked: Vec<CrackedEntry>,
    pub error: Option<String>,
}

// ─────────────────────────────────────────────────
// State
// ─────────────────────────────────────────────────

pub struct HashcatActive {
    pub stop_flag: Arc<AtomicBool>,
    pub hash_file: String,
}

/// Managed Tauri state for the active hashcat post-processing session.
pub struct HashcatState(pub Arc<Mutex<Option<HashcatActive>>>);

impl HashcatState {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }
}

struct HashcatSessionGuard {
    state: Arc<Mutex<Option<HashcatActive>>>,
    token: Arc<AtomicBool>,
}

impl Drop for HashcatSessionGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            let matches_current = guard
                .as_ref()
                .map(|active| Arc::ptr_eq(&active.stop_flag, &self.token))
                .unwrap_or(false);
            if matches_current {
                *guard = None;
            }
        }
    }
}

// ─────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────

fn emit_hashcat_status(app: &EventSink, event: HashcatStatusEvent) {
    let _ = app.emit("hashcat-status", event);
}

fn device_events(status: &crack::HashcatLiveStatus) -> Vec<HashcatDeviceEvent> {
    status
        .devices
        .iter()
        .map(|d| HashcatDeviceEvent {
            device_id: d.device_id,
            name: d.name.clone(),
            kind: d.kind.clone(),
            speed_hps: d.speed_hps,
            temp_c: d.temp_c,
            util_pct: d.util_pct,
        })
        .collect()
}

fn sum_speed(status: &crack::HashcatLiveStatus) -> u64 {
    status.devices.iter().map(|d| d.speed_hps).sum()
}

fn phase_label(status: &crack::HashcatLiveStatus) -> &'static str {
    match status.status_code {
        0 => "starting",
        1 | 2 => "starting",
        3 => "running",
        4 => "paused",
        5 => "exhausted",
        6 => "cracked",
        7 | 8 | 10 | 11 | 14 => "aborted",
        13 => "error",
        _ => "running",
    }
}

fn status_progress(status: &crack::HashcatLiveStatus) -> f32 {
    if status.progress_total > 0 {
        (status.progress_current as f64 / status.progress_total as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

fn format_speed(speed_hps: u64) -> String {
    if speed_hps >= 1_000_000_000 {
        format!("{:.2} GH/s", speed_hps as f64 / 1_000_000_000.0)
    } else if speed_hps >= 1_000_000 {
        format!("{:.2} MH/s", speed_hps as f64 / 1_000_000.0)
    } else if speed_hps >= 1_000 {
        format!("{:.2} kH/s", speed_hps as f64 / 1_000.0)
    } else {
        format!("{} H/s", speed_hps)
    }
}

fn running_message(status: &crack::HashcatLiveStatus) -> String {
    let speed = sum_speed(status);
    let pct = status_progress(status) * 100.0;
    if speed > 0 {
        format!(
            "Cracking with hashcat — {:.1}% · {} · {} recovered",
            pct,
            format_speed(speed),
            status.recovered
        )
    } else {
        format!(
            "Cracking with hashcat — {:.1}% · {} recovered",
            pct, status.recovered
        )
    }
}

fn map_live_status(
    status: &crack::HashcatLiveStatus,
    hash_file: &str,
    wordlist: Option<&str>,
    cracked_file: &str,
    running: bool,
) -> HashcatStatusEvent {
    let phase = phase_label(status).to_string();
    let message = if phase == "running" || phase == "starting" {
        running_message(status)
    } else if phase == "cracked" {
        format!("Password recovered for {} hash(es)!", status.recovered)
    } else if phase == "exhausted" {
        "Exhausted — hash not recovered.".to_string()
    } else {
        running_message(status)
    };
    HashcatStatusEvent {
        running: running && matches!(phase.as_str(), "running" | "starting" | "paused"),
        hash_file: hash_file.to_string(),
        wordlist: wordlist.map(str::to_string),
        cracked_file: Some(cracked_file.to_string()),
        phase,
        message,
        progress: status_progress(status),
        status_code: Some(status.status_code),
        recovered: Some(status.recovered),
        total_hashes: Some(status.total_hashes),
        speed_hps: Some(sum_speed(status)),
        eta_secs: status.eta_secs,
        time_running: Some(status.time_running),
        devices: device_events(status),
        cracked: Vec::new(),
        error: None,
    }
}

#[cfg(unix)]
fn signal_process(pid: u32, signal: i32) {
    unsafe {
        libc::kill(pid as i32, signal);
    }
}

// ─────────────────────────────────────────────────
// Commands
// ─────────────────────────────────────────────────

/// Probe hashcat availability/version, GPU/CPU devices and host wordlists.
#[tauri::command]
pub async fn get_crack_environment() -> Result<CrackEnvironment, AetherError> {
    tokio::task::spawn_blocking(crack::detect_crack_environment)
        .await
        .map_err(|e| AetherError::CaptureError(format!("Background task error: {}", e)))
}

/// Extract a hashcat mode-22000 hash file from a saved `.pcap`/`.pcapng`
/// capture using hcxpcapngtool. The hash file is written next to the capture
/// with the same stem and a `.22000` extension.
#[tauri::command]
pub async fn extract_hash_file(pcap_path: String) -> Result<HashExtractionResult, AetherError> {
    tokio::task::spawn_blocking(move || {
        let capture = PathBuf::from(pcap_path.trim());
        if !capture.is_file() {
            return Err(AetherError::CommandFailed {
                command: "extract_hash_file".into(),
                detail: format!("Capture file not found: {}", capture.display()),
            });
        }
        if !external_audit::command_exists("hcxpcapngtool") {
            return Err(AetherError::CommandFailed {
                command: "extract_hash_file".into(),
                detail:
                    "hcxpcapngtool is not installed. Install hcxtools (sudo apt install hcxtools)."
                        .into(),
            });
        }
        let capture_str = capture.to_string_lossy().to_string();
        let hash_path = crack::hash_file_for_capture(&capture_str);
        let hashes =
            external_audit::convert_capture_to_hashes(&capture, Path::new(&hash_path), None, None)?;
        Ok(HashExtractionResult {
            hash_file: hash_path,
            hashes,
        })
    })
    .await
    .map_err(|e| AetherError::CaptureError(format!("Background task error: {}", e)))?
}

/// Read previously recovered plaintext entries for a `.22000` hash file.
#[tauri::command]
pub async fn read_cracked_result(hash_file: String) -> Result<Vec<CrackedEntry>, AetherError> {
    let cracked_path = crack::cracked_file_for_hash(&hash_file);
    Ok(crack::read_cracked_file(Path::new(&cracked_path)))
}

/// Core hashcat launcher callable from both Tauri commands and the web server.
pub async fn start_hashcat_crack_impl(
    hash_file: String,
    wordlist: String,
    optimized_kernel: Option<bool>,
    workload_profile: Option<u8>,
    options: Option<crack::HashcatCrackOptions>,
    state: &HashcatState,
    app_handle: EventSink,
) -> Result<HashcatResult, AetherError> {
    let opts = options.unwrap_or_default();
    let mode =
        crack::HashcatAttackMode::parse(Some(opts.attack_mode.as_str())).map_err(|detail| {
            AetherError::CommandFailed {
                command: "start_hashcat_crack".into(),
                detail,
            }
        })?;
    let hash_path = PathBuf::from(hash_file.trim());
    let wordlist_trimmed = wordlist.trim();

    info!(
        "[cmd] start_hashcat_crack: hash={}, wordlist={}, mode={}, rule={:?}, mask={:?}, -O={:?}, -w={:?}",
        hash_path.display(),
        wordlist_trimmed,
        mode.code(),
        opts.rule_file,
        opts.mask,
        optimized_kernel,
        workload_profile
    );

    if !external_audit::command_exists("hashcat") {
        return Err(AetherError::CommandFailed {
            command: "hashcat".into(),
            detail: "hashcat is not installed. Install it with: sudo apt install hashcat".into(),
        });
    }
    if !hash_path.is_file() {
        return Err(AetherError::CommandFailed {
            command: "start_hashcat_crack".into(),
            detail: format!("Hash file not found: {}", hash_path.display()),
        });
    }
    if !crack::is_wpa_hash_file(&hash_path) {
        return Err(AetherError::CommandFailed {
            command: "start_hashcat_crack".into(),
            detail: format!(
                "'{}' does not contain a valid WPA* mode-22000 hash line.",
                hash_path.display()
            ),
        });
    }

    let wordlist_str = if mode.needs_wordlist() {
        let wordlist_path = PathBuf::from(wordlist_trimmed);
        if !wordlist_path.is_file() {
            return Err(AetherError::CommandFailed {
                command: "start_hashcat_crack".into(),
                detail: format!("Wordlist not found: {}", wordlist_path.display()),
            });
        }
        wordlist_path.to_string_lossy().to_string()
    } else {
        String::new()
    };

    let hash_file_str = hash_path.to_string_lossy().to_string();
    let cracked_file = crack::cracked_file_for_hash(&hash_file_str);
    let args = crack::build_hashcat_args_with_options(
        &hash_file_str,
        &wordlist_str,
        &cracked_file,
        optimized_kernel.unwrap_or(true),
        workload_profile,
        &opts,
    )
    .map_err(|detail| AetherError::CommandFailed {
        command: "start_hashcat_crack".into(),
        detail,
    })?;
    let attack_description = crack::describe_attack_options(&opts);
    let wordlist_event = (!wordlist_str.is_empty()).then(|| wordlist_str.clone());

    let state_arc = Arc::clone(&state.0);
    let mut guard = state_arc
        .lock()
        .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;
    if guard.is_some() {
        return Err(AetherError::CaptureError(
            "A hashcat cracking session is already running. Stop it before starting another."
                .into(),
        ));
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    *guard = Some(HashcatActive {
        stop_flag: Arc::clone(&stop_flag),
        hash_file: hash_file_str.clone(),
    });
    drop(guard);

    let session_guard = HashcatSessionGuard {
        state: Arc::clone(&state_arc),
        token: Arc::clone(&stop_flag),
    };

    let app_cb = app_handle.clone();
    let hash_cb = hash_file_str.clone();
    let wordlist_cb = wordlist_event.clone();
    let cracked_cb = cracked_file.clone();

    std::thread::Builder::new()
        .name("aether-hashcat".into())
        .spawn(move || {
            let _guard = session_guard;

            // Start with clean outfile so stale results are not confused with
            // this run's results.
            let _ = std::fs::remove_file(&cracked_cb);

            emit_hashcat_status(
                &app_cb,
                HashcatStatusEvent {
                    running: true,
                    hash_file: hash_cb.clone(),
                    wordlist: wordlist_cb.clone(),
                    cracked_file: Some(cracked_cb.clone()),
                    phase: "starting".into(),
                    message: format!("Launching hashcat mode 22000 ({})…", attack_description),
                    progress: 0.0,
                    status_code: None,
                    recovered: Some(0),
                    total_hashes: None,
                    speed_hps: None,
                    eta_secs: None,
                    time_running: None,
                    devices: Vec::new(),
                    cracked: Vec::new(),
                    error: None,
                },
            );

            let mut hashcat_cmd = Command::new("hashcat");
            crack::configure_hashcat_command(&mut hashcat_cmd);
            let mut child = match hashcat_cmd
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(child) => child,
                Err(e) => {
                    emit_hashcat_status(
                        &app_cb,
                        HashcatStatusEvent {
                            running: false,
                            hash_file: hash_cb.clone(),
                            wordlist: wordlist_cb.clone(),
                            cracked_file: Some(cracked_cb.clone()),
                            phase: "error".into(),
                            message: format!("Failed to start hashcat: {}", e),
                            progress: 0.0,
                            status_code: None,
                            recovered: Some(0),
                            total_hashes: None,
                            speed_hps: None,
                            eta_secs: None,
                            time_running: None,
                            devices: Vec::new(),
                            cracked: Vec::new(),
                            error: Some(e.to_string()),
                        },
                    );
                    return;
                }
            };

            let pid = child.id();
            let (tx, rx) = mpsc::channel::<String>();
            let tx_out = tx.clone();
            let stdout_handle = child.stdout.take().map(|stdout| {
                std::thread::spawn(move || {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().map_while(Result::ok) {
                        if tx_out.send(line).is_err() {
                            break;
                        }
                    }
                })
            });
            let tx_err = tx.clone();
            let stderr_handle = child.stderr.take().map(|stderr| {
                std::thread::spawn(move || {
                    let reader = BufReader::new(stderr);
                    for line in reader.lines().map_while(Result::ok) {
                        if tx_err.send(line).is_err() {
                            break;
                        }
                    }
                })
            });
            drop(tx);

            let mut last_status: Option<crack::HashcatLiveStatus> = None;
            let mut last_devices: Vec<HashcatDeviceEvent> = Vec::new();
            let mut tail_lines: Vec<String> = Vec::new();
            let mut stop_signaled = false;
            let mut kill_deadline: Option<Instant> = None;
            let mut exit_status = None;

            loop {
                if stop_flag.load(Ordering::Relaxed) && !stop_signaled {
                    stop_signaled = true;
                    #[cfg(unix)]
                    signal_process(pid, libc::SIGINT);
                    #[cfg(not(unix))]
                    {
                        let _ = child.kill();
                    }
                    kill_deadline = Some(Instant::now() + Duration::from_secs(4));
                }
                if let Some(deadline) = kill_deadline {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        kill_deadline = None;
                    }
                }

                match rx.recv_timeout(Duration::from_millis(120)) {
                    Ok(line) => {
                        if let Some(status) = crack::parse_hashcat_status_line(&line) {
                            last_devices = device_events(&status);
                            emit_hashcat_status(
                                &app_cb,
                                map_live_status(
                                    &status,
                                    &hash_cb,
                                    wordlist_cb.as_deref(),
                                    &cracked_cb,
                                    !stop_signaled && !stop_flag.load(Ordering::Relaxed),
                                ),
                            );
                            last_status = Some(status);
                        } else if !line.trim().is_empty() {
                            tail_lines.push(line);
                            if tail_lines.len() > 24 {
                                tail_lines.remove(0);
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }

                match child.try_wait() {
                    Ok(Some(status)) => {
                        exit_status = Some(status);
                        break;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        warn!("Error polling hashcat process: {}", e);
                        break;
                    }
                }
            }

            let _ = child.wait();
            if let Some(handle) = stdout_handle {
                let _ = handle.join();
            }
            if let Some(handle) = stderr_handle {
                let _ = handle.join();
            }
            // Drain any final JSON status lines still queued.
            while let Ok(line) = rx.try_recv() {
                if let Some(status) = crack::parse_hashcat_status_line(&line) {
                    last_devices = device_events(&status);
                    last_status = Some(status);
                } else if !line.trim().is_empty() {
                    tail_lines.push(line);
                }
            }

            let cracked = crack::read_cracked_file(Path::new(&cracked_cb));
            let was_stopped = stop_flag.load(Ordering::Relaxed) || stop_signaled;
            let last_code = last_status.as_ref().map(|s| s.status_code);
            let exit_code = exit_status.and_then(|s| s.code());

            let (phase, message, error) = if was_stopped {
                let msg = if cracked.is_empty() {
                    "Hashcat stopped.".to_string()
                } else {
                    format!(
                        "Hashcat stopped — {} password(s) recovered before stopping.",
                        cracked.len()
                    )
                };
                ("stopped", msg, None)
            } else if !cracked.is_empty() || last_code == Some(6) {
                let summary = cracked
                    .iter()
                    .map(|c| {
                        format!(
                            "{} → {}",
                            c.hash.chars().take(16).collect::<String>(),
                            c.plaintext
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
                (
                    "cracked",
                    format!(
                        "Cracked! {} password(s) recovered: {}",
                        cracked.len(),
                        summary
                    ),
                    None,
                )
            } else if last_code == Some(5) || exit_code == Some(1) {
                (
                    "exhausted",
                    "Exhausted — no matching password found for this handshake.".to_string(),
                    None,
                )
            } else {
                let tail = tail_lines
                    .iter()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .cloned()
                    .unwrap_or_else(|| format!("hashcat exited with status {:?}", exit_code));
                ("error", format!("hashcat failed: {}", tail), Some(tail))
            };

            let recovered = if !cracked.is_empty() {
                cracked.len() as u32
            } else {
                last_status.as_ref().map(|s| s.recovered).unwrap_or(0)
            };
            let total = last_status
                .as_ref()
                .filter(|s| s.total_hashes > 0)
                .map(|s| s.total_hashes);

            emit_hashcat_status(
                &app_cb,
                HashcatStatusEvent {
                    running: false,
                    hash_file: hash_cb.clone(),
                    wordlist: wordlist_cb.clone(),
                    cracked_file: Some(cracked_cb.clone()),
                    phase: phase.into(),
                    message,
                    progress: if phase == "cracked" {
                        1.0
                    } else {
                        last_status.as_ref().map(status_progress).unwrap_or(0.0)
                    },
                    status_code: last_code,
                    recovered: Some(recovered),
                    total_hashes: total,
                    speed_hps: last_status.as_ref().map(sum_speed),
                    eta_secs: last_status.as_ref().and_then(|s| s.eta_secs),
                    time_running: last_status.as_ref().map(|s| s.time_running),
                    devices: last_devices,
                    cracked,
                    error,
                },
            );
        })
        .map_err(|e| AetherError::CaptureError(format!("Failed to spawn hashcat worker: {}", e)))?;

    Ok(HashcatResult {
        success: true,
        message: "hashcat mode-22000 cracking started.".into(),
        hash_file: Some(hash_file_str),
        cracked_file: Some(cracked_file),
    })
}

/// Launch a hashcat mode-22000 attack against an extracted hash file.
#[tauri::command]
pub async fn start_hashcat_crack(
    hash_file: String,
    wordlist: String,
    optimized_kernel: Option<bool>,
    workload_profile: Option<u8>,
    options: Option<crack::HashcatCrackOptions>,
    state: tauri::State<'_, HashcatState>,
    app_handle: tauri::AppHandle,
) -> Result<HashcatResult, AetherError> {
    start_hashcat_crack_impl(
        hash_file,
        wordlist,
        optimized_kernel,
        workload_profile,
        options,
        state.inner(),
        EventSink::from_tauri(app_handle),
    )
    .await
}

/// Core hashcat stop handler callable from both Tauri and the web server.
pub async fn stop_hashcat_crack_impl(state: &HashcatState) -> Result<HashcatResult, AetherError> {
    info!("[cmd] stop_hashcat_crack");
    let guard = state
        .0
        .lock()
        .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;
    match guard.as_ref() {
        Some(active) => {
            active.stop_flag.store(true, Ordering::SeqCst);
            Ok(HashcatResult {
                success: true,
                message: "Stopping hashcat…".into(),
                hash_file: Some(active.hash_file.clone()),
                cracked_file: None,
            })
        }
        None => Ok(HashcatResult {
            success: true,
            message: "No hashcat session was running.".into(),
            hash_file: None,
            cracked_file: None,
        }),
    }
}

/// Stop the active hashcat session (sends SIGINT so hashcat can clean up).
#[tauri::command]
pub async fn stop_hashcat_crack(
    state: tauri::State<'_, HashcatState>,
) -> Result<HashcatResult, AetherError> {
    stop_hashcat_crack_impl(state.inner()).await
}

/// Stop any active hashcat session held in `HashcatState`.
pub fn cleanup_state(state: &HashcatState) {
    if let Ok(guard) = state.0.lock() {
        if let Some(active) = guard.as_ref() {
            active.stop_flag.store(true, Ordering::SeqCst);
        }
    }
}

/// Stop any active hashcat session on app shutdown.
pub fn cleanup_on_exit(app_handle: &tauri::AppHandle) {
    if let Some(state) = app_handle.try_state::<HashcatState>() {
        cleanup_state(state.inner());
    }
}
