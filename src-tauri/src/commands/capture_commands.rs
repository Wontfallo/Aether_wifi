//! Tauri IPC command handlers for packet capture operations.
//!
//! All commands are async and offload pcap/thread work onto Tokio's blocking pool
//! so the GTK/WebKitGTK UI thread is never blocked.
//!
//! Incoming raw 802.11 frames (Management, Control, AND Data) are aggregated inside
//! Rust into per-frequency `SpectrumBin`s + enriched per-BSSID AP records and flushed
//! to the frontend as a single `"beacon-batch"` event every 250ms.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use log::{info, warn};
use tauri::Manager;

use crate::error::AetherError;
use crate::network::{
    self, BeaconBatch, BeaconFrame, CaptureHandle, CaptureStatus, CaptureStoppedEvent, SpectrumBin,
};
use crate::runtime::EventSink;

/// Maximum chronological samples kept per 250ms batch window (for Hunt time-series).
const MAX_BATCH_SAMPLES: usize = 128;

/// Maximum unique client MACs tracked per BSSID.
const MAX_CLIENTS_PER_AP: usize = 32;

/// Slice interval for responsive stop polling inside the batch emitter loop.
const EMIT_POLL_SLICE: Duration = Duration::from_millis(50);
const EMIT_POLL_SLICES: usize = 5; // 5 * 50ms = 250ms (~4 Hz IPC updates)

/// Managed Tauri state holding the active capture session (if any).
pub struct CaptureState(pub Arc<Mutex<Option<CaptureHandle>>>);

impl CaptureState {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }
}

struct FreqBinAccum {
    channel: u8,
    peak_dbm: i8,
    rssi_sum: i64,
    rssi_count: u32,
    noise_dbm: Option<i8>,
    packet_count: u32,
    mgmt_count: u32,
    data_count: u32,
    ctrl_count: u32,
    bytes: u64,
}

#[derive(Default)]
struct ApTrafficStats {
    data_frames: u64,
    total_bytes: u64,
    clients: HashSet<String>,
}

#[derive(Default)]
struct TelemetryAccumulator {
    /// Latest beacon seen in this 250ms window per BSSID.
    window_latest: HashMap<String, BeaconFrame>,
    /// Persistent metadata cache per BSSID so data-only windows still update UI stats.
    known_aps: HashMap<String, BeaconFrame>,
    /// Cumulative raw traffic & observed stations per BSSID across the capture session.
    ap_traffic: HashMap<String, ApTrafficStats>,
    /// BSSIDs whose traffic stats changed in this window (even if no beacon arrived).
    dirty_bssids: HashSet<String>,
    /// Chronological beacon samples for Hunt mode.
    samples: Vec<BeaconFrame>,
    /// Per-frequency RF power & raw packet counts in this 250ms window.
    freq_bins: HashMap<u16, FreqBinAccum>,
    beacon_count: u64,
    raw_packet_count: u64,
    raw_bytes: u64,
}

impl TelemetryAccumulator {
    fn record_observation(&mut self, obs: network::RawFrameObservation) {
        self.raw_packet_count += 1;
        self.raw_bytes += obs.packet_len as u64;

        // 1. Accumulate raw RF energy per frequency bin (drives simulated spectrum + waterfall)
        if obs.frequency_mhz > 0 && obs.rssi < 0 && obs.rssi > -125 {
            let entry = self
                .freq_bins
                .entry(obs.frequency_mhz)
                .or_insert_with(|| FreqBinAccum {
                    channel: obs.channel,
                    peak_dbm: obs.rssi,
                    rssi_sum: 0,
                    rssi_count: 0,
                    noise_dbm: obs.noise_dbm,
                    packet_count: 0,
                    mgmt_count: 0,
                    data_count: 0,
                    ctrl_count: 0,
                    bytes: 0,
                });

            if obs.rssi > entry.peak_dbm {
                entry.peak_dbm = obs.rssi;
            }
            entry.rssi_sum += obs.rssi as i64;
            entry.rssi_count += 1;
            if entry.noise_dbm.is_none() && obs.noise_dbm.is_some() {
                entry.noise_dbm = obs.noise_dbm;
            }
            if entry.channel == 0 && obs.channel > 0 {
                entry.channel = obs.channel;
            }
            entry.packet_count += 1;
            entry.bytes += obs.packet_len as u64;
            match obs.frame_type {
                0 => entry.mgmt_count += 1,
                1 => entry.ctrl_count += 1,
                2 => entry.data_count += 1,
                _ => {}
            }
        }

        // 2. Track per-BSSID raw traffic & client stations
        if let Some(ref bssid) = obs.bssid {
            let stats = self.ap_traffic.entry(bssid.clone()).or_default();
            stats.total_bytes += obs.packet_len as u64;
            if obs.frame_type == 2 {
                stats.data_frames += 1;
                self.dirty_bssids.insert(bssid.clone());
            }
            if let Some(ref client) = obs.client_mac {
                if client != bssid && stats.clients.len() < MAX_CLIENTS_PER_AP {
                    if stats.clients.insert(client.clone()) {
                        self.dirty_bssids.insert(bssid.clone());
                    }
                }
            }
        }

        // 3. Process enriched Beacon / Probe-Response frame
        if let Some(mut beacon) = obs.beacon {
            self.beacon_count += 1;

            // Preserve discovered SSID if a subsequent frame is hidden/empty
            if beacon.ssid.is_empty() {
                if let Some(prev) = self.known_aps.get(&beacon.bssid) {
                    if !prev.ssid.is_empty() {
                        beacon.ssid = prev.ssid.clone();
                    }
                }
            }

            // Attach cumulative traffic stats
            if let Some(stats) = self.ap_traffic.get(&beacon.bssid) {
                beacon.data_frames = stats.data_frames;
                beacon.total_bytes = stats.total_bytes;
                beacon.client_count = stats.clients.len() as u32;
                beacon.clients = stats.clients.iter().take(16).cloned().collect();
            }

            self.known_aps.insert(beacon.bssid.clone(), beacon.clone());
            self.window_latest
                .insert(beacon.bssid.clone(), beacon.clone());

            if self.samples.len() < MAX_BATCH_SAMPLES {
                self.samples.push(beacon);
            }
        }
    }

    fn drain_batch(
        &mut self,
        window_ms: u64,
        current_channel: u16,
        channel_lock: Option<u16>,
    ) -> Option<BeaconBatch> {
        // Merge dirty traffic-only updates into window_latest so Inspector stays live
        for bssid in self.dirty_bssids.drain() {
            if let Some(stats) = self.ap_traffic.get(&bssid) {
                if let Some(known) = self.known_aps.get_mut(&bssid) {
                    known.data_frames = stats.data_frames;
                    known.total_bytes = stats.total_bytes;
                    known.client_count = stats.clients.len() as u32;
                    known.clients = stats.clients.iter().take(16).cloned().collect();
                    self.window_latest
                        .entry(bssid)
                        .or_insert_with(|| known.clone());
                }
            }
        }

        let latest: Vec<BeaconFrame> = self.window_latest.drain().map(|(_, v)| v).collect();
        let samples = std::mem::take(&mut self.samples);
        let frame_count = self.beacon_count;
        let raw_packet_count = self.raw_packet_count;
        let raw_bytes = self.raw_bytes;
        self.beacon_count = 0;
        self.raw_packet_count = 0;
        self.raw_bytes = 0;

        let mut spectrum_bins: Vec<SpectrumBin> = self
            .freq_bins
            .drain()
            .map(|(frequency_mhz, acc)| {
                let avg = if acc.rssi_count > 0 {
                    (acc.rssi_sum / acc.rssi_count as i64).clamp(-127, -1) as i8
                } else {
                    acc.peak_dbm
                };
                SpectrumBin {
                    frequency_mhz,
                    channel: acc.channel,
                    peak_dbm: acc.peak_dbm,
                    avg_dbm: avg,
                    noise_dbm: acc.noise_dbm,
                    packet_count: acc.packet_count,
                    mgmt_count: acc.mgmt_count,
                    data_count: acc.data_count,
                    ctrl_count: acc.ctrl_count,
                    bytes: acc.bytes,
                }
            })
            .collect();
        spectrum_bins.sort_by_key(|b| b.frequency_mhz);

        Some(BeaconBatch {
            latest,
            samples,
            frame_count,
            raw_packet_count,
            raw_bytes,
            spectrum_bins,
            window_ms,
            current_channel,
            channel_lock,
        })
    }
}

/// Snapshot of a temporary capture pause so it can be resumed after an
/// external audit tool (hcxdumptool/bettercap) hands the interface back.
#[derive(Debug, Clone)]
pub(crate) struct PausedCapture {
    pub interface_name: String,
    pub channel_lock: Option<u16>,
}

/// Temporarily stop the beacon sniffer if it owns `interface_name`, returning
/// the info needed to resume it. Does not emit `capture-stopped` so the UI
/// keeps its capture state and events simply resume when the external engine
/// finishes.
pub(crate) fn pause_capture_for_external(
    state: &Arc<Mutex<Option<CaptureHandle>>>,
    interface_name: &str,
) -> Option<PausedCapture> {
    let handle_opt = {
        let mut guard = state.lock().ok()?;
        let matches = guard
            .as_ref()
            .map(|h| h.is_active() && h.interface_name() == interface_name)
            .unwrap_or(false);
        if matches {
            guard.take()
        } else {
            None
        }
    };
    handle_opt.map(|mut handle| {
        let paused = PausedCapture {
            interface_name: handle.interface_name().to_string(),
            channel_lock: handle.channel_lock(),
        };
        handle.stop();
        paused
    })
}

/// Resume a previously paused beacon sniffer session.
pub(crate) fn resume_capture_session(
    paused: PausedCapture,
    state: Arc<Mutex<Option<CaptureHandle>>>,
    events: EventSink,
) -> Result<CaptureStatus, AetherError> {
    start_capture_session(paused.interface_name, paused.channel_lock, state, events)
}

/// Core capture startup callable from both Tauri commands and the web server.
pub async fn start_capture_impl(
    interface_name: String,
    channel_lock: Option<u16>,
    state: &CaptureState,
    events: EventSink,
) -> Result<CaptureStatus, AetherError> {
    info!(
        "[cmd] start_capture: iface={}, channel_lock={:?}",
        interface_name, channel_lock
    );

    let state_arc = Arc::clone(&state.0);
    let iface = interface_name.trim().to_string();
    if iface.is_empty() {
        return Err(AetherError::InterfaceNotFound(
            "empty interface name".into(),
        ));
    }

    tokio::task::spawn_blocking(move || {
        start_capture_session(iface, channel_lock, state_arc, events)
    })
    .await
    .map_err(|e| AetherError::CaptureError(format!("Background task error: {}", e)))?
}

/// Start capturing raw 802.11 frames & beacons on a monitor-mode interface.
#[tauri::command]
pub async fn start_capture(
    interface_name: String,
    channel_lock: Option<u16>,
    state: tauri::State<'_, CaptureState>,
    app_handle: tauri::AppHandle,
) -> Result<CaptureStatus, AetherError> {
    start_capture_impl(
        interface_name,
        channel_lock,
        state.inner(),
        EventSink::from_tauri(app_handle),
    )
    .await
}

/// Synchronous capture startup shared by the Tauri command and external-audit
/// resume path.
pub(crate) fn start_capture_session(
    iface: String,
    channel_lock: Option<u16>,
    state_arc: Arc<Mutex<Option<CaptureHandle>>>,
    handle_clone: EventSink,
) -> Result<CaptureStatus, AetherError> {
    {
        let mut guard = state_arc
            .lock()
            .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;

        if let Some(existing) = guard.as_ref() {
            if existing.is_active() {
                return Err(AetherError::CaptureAlreadyRunning(
                    existing.interface_name().to_string(),
                ));
            }
        }
        if let Some(mut dead) = guard.take() {
            drop(guard);
            dead.stop();
        }
    }

    let lock_atomic = Arc::new(AtomicU16::new(channel_lock.unwrap_or(0)));
    let active_ch_atomic = Arc::new(AtomicU16::new(channel_lock.unwrap_or(0)));

    let accumulator = Arc::new(Mutex::new(TelemetryAccumulator::default()));
    let acc_for_cb = Arc::clone(&accumulator);

    let state_for_exit = Arc::clone(&state_arc);
    let app_for_exit = handle_clone.clone();
    let iface_for_exit = iface.clone();

    let mut capture_handle = network::packet_sniffer::start_capture_raw(
        &iface,
        Arc::clone(&lock_atomic),
        Arc::clone(&active_ch_atomic),
        move |obs| {
            if let Ok(mut acc) = acc_for_cb.lock() {
                acc.record_observation(obs);
            }
        },
        move |fatal_err| {
            if let Some(err_msg) = fatal_err {
                if let Ok(mut guard) = state_for_exit.lock() {
                    if let Some(handle) = guard.as_ref() {
                        if !handle.is_active() {
                            let _ = guard.take();
                        }
                    }
                }
                let _ = app_for_exit.emit(
                    "capture-stopped",
                    CaptureStoppedEvent {
                        interface_name: iface_for_exit,
                        reason: "error".into(),
                        error: Some(err_msg),
                    },
                );
            }
        },
    )?;

    // Spawn lightweight batch emitter thread (~4 Hz IPC updates)
    let stop_flag = capture_handle.stop_flag();
    let acc_for_emit = Arc::clone(&accumulator);
    let app_for_emit = handle_clone;
    let iface_for_emit = iface.clone();
    let lock_for_emit = Arc::clone(&lock_atomic);
    let active_ch_for_emit = Arc::clone(&active_ch_atomic);

    if let Ok(emitter_thread) = std::thread::Builder::new()
        .name(format!("aether-emitter-{}", iface))
        .spawn(move || {
            let mut last_flush = Instant::now();

            while !stop_flag.load(Ordering::Relaxed) {
                for _ in 0..EMIT_POLL_SLICES {
                    if stop_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(EMIT_POLL_SLICE);
                }

                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }

                let elapsed_ms = last_flush.elapsed().as_millis().max(1) as u64;
                last_flush = Instant::now();

                let current_ch = active_ch_for_emit.load(Ordering::Relaxed);
                let locked_raw = lock_for_emit.load(Ordering::Relaxed);
                let lock_opt = if locked_raw == 0 {
                    None
                } else {
                    Some(locked_raw)
                };

                let batch_opt = match acc_for_emit.lock() {
                    Ok(mut acc) => acc.drain_batch(elapsed_ms, current_ch, lock_opt),
                    Err(_) => None,
                };

                // Always emit steady 4 Hz sweeps while capturing so the live RF waterfall
                // scrolls smoothly and decays cleanly even during quiet intervals.
                if let Some(batch) = batch_opt {
                    if let Err(e) = app_for_emit.emit("beacon-batch", &batch) {
                        warn!(
                            "Failed to emit beacon-batch event on '{}': {}",
                            iface_for_emit, e
                        );
                    }
                }
            }
        })
    {
        capture_handle.set_aux_thread(emitter_thread);
    }

    let ch_lock = capture_handle.channel_lock();
    let current_ch = capture_handle.current_channel();

    let mut guard = state_arc
        .lock()
        .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;
    *guard = Some(capture_handle);

    Ok(CaptureStatus {
        interface_name: iface,
        active: true,
        message: "Capture active. Streaming raw RF telemetry & beacons.".into(),
        channel_lock: ch_lock,
        current_channel: current_ch,
    })
}

/// Core capture stop callable from both Tauri commands and the web server.
pub async fn stop_capture_impl(
    state: &CaptureState,
    events: EventSink,
) -> Result<CaptureStatus, AetherError> {
    info!("[cmd] stop_capture");

    let state_arc = Arc::clone(&state.0);

    tokio::task::spawn_blocking(move || {
        let handle_opt = {
            let mut guard = state_arc
                .lock()
                .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;
            guard.take()
        };

        match handle_opt {
            Some(mut handle) => {
                let iface = handle.interface_name().to_string();
                handle.stop();
                let _ = events.emit(
                    "capture-stopped",
                    CaptureStoppedEvent {
                        interface_name: iface.clone(),
                        reason: "stopped".into(),
                        error: None,
                    },
                );
                Ok(CaptureStatus {
                    interface_name: iface,
                    active: false,
                    message: "Capture stopped.".into(),
                    channel_lock: None,
                    current_channel: 0,
                })
            }
            None => Ok(CaptureStatus {
                interface_name: String::new(),
                active: false,
                message: "No capture was running.".into(),
                channel_lock: None,
                current_channel: 0,
            }),
        }
    })
    .await
    .map_err(|e| AetherError::CaptureError(format!("Background task error: {}", e)))?
}

/// Stop the active capture session without blocking the UI thread.
#[tauri::command]
pub async fn stop_capture(
    state: tauri::State<'_, CaptureState>,
    app_handle: tauri::AppHandle,
) -> Result<CaptureStatus, AetherError> {
    stop_capture_impl(state.inner(), EventSink::from_tauri(app_handle)).await
}

/// Core capture status query callable from both Tauri and web server.
pub async fn capture_status_impl(state: &CaptureState) -> Result<CaptureStatus, AetherError> {
    let guard = state
        .0
        .lock()
        .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;

    match guard.as_ref() {
        Some(h) if h.is_active() => Ok(CaptureStatus {
            interface_name: h.interface_name().to_string(),
            active: true,
            message: "Capture is running.".into(),
            channel_lock: h.channel_lock(),
            current_channel: h.current_channel(),
        }),
        _ => Ok(CaptureStatus {
            interface_name: String::new(),
            active: false,
            message: "No active capture.".into(),
            channel_lock: None,
            current_channel: 0,
        }),
    }
}

/// Check whether a capture is currently active and return interface & channel state.
#[tauri::command]
pub async fn capture_status(
    state: tauri::State<'_, CaptureState>,
) -> Result<CaptureStatus, AetherError> {
    capture_status_impl(state.inner()).await
}

/// Core channel lock handler callable from both Tauri and web server.
pub async fn set_channel_lock_impl(
    channel: Option<u16>,
    interface_name: Option<String>,
    state: &CaptureState,
) -> Result<CaptureStatus, AetherError> {
    let normalized = channel.filter(|&c| c > 0);
    info!(
        "[cmd] set_channel_lock: channel={:?}, iface={:?}",
        normalized, interface_name
    );

    let state_arc = Arc::clone(&state.0);

    tokio::task::spawn_blocking(move || {
        let active_iface = {
            let guard = state_arc
                .lock()
                .map_err(|e| AetherError::CaptureError(format!("Lock poisoned: {}", e)))?;

            if let Some(handle) = guard.as_ref().filter(|h| h.is_active()) {
                handle.set_channel_lock(normalized);
                Some((
                    handle.interface_name().to_string(),
                    handle.current_channel(),
                ))
            } else {
                None
            }
        };

        if let Some((iface, current_ch)) = active_iface {
            if let Some(ch) = normalized {
                let _ = network::packet_sniffer::tune_channel(&iface, ch);
            }
            return Ok(CaptureStatus {
                interface_name: iface,
                active: true,
                message: match normalized {
                    Some(ch) => format!("Channel locked to CH {}.", ch),
                    None => "Resumed automatic channel hopping.".into(),
                },
                channel_lock: normalized,
                current_channel: normalized.unwrap_or(current_ch),
            });
        }

        if let (Some(iface), Some(ch)) = (interface_name, normalized) {
            network::packet_sniffer::tune_channel(&iface, ch).map_err(AetherError::CaptureError)?;
            return Ok(CaptureStatus {
                interface_name: iface,
                active: false,
                message: format!("Tuned interface to CH {}.", ch),
                channel_lock: Some(ch),
                current_channel: ch,
            });
        }

        Ok(CaptureStatus {
            interface_name: String::new(),
            active: false,
            message: match normalized {
                Some(ch) => format!("Channel lock queued for CH {}.", ch),
                None => "Auto-hop enabled.".into(),
            },
            channel_lock: normalized,
            current_channel: normalized.unwrap_or(0),
        })
    })
    .await
    .map_err(|e| AetherError::CaptureError(format!("Background task error: {}", e)))?
}

/// Lock the active capture (or specified interface) to a specific channel,
/// or pass `None` / `Some(0)` to resume automatic channel hopping.
#[tauri::command]
pub async fn set_channel_lock(
    channel: Option<u16>,
    interface_name: Option<String>,
    state: tauri::State<'_, CaptureState>,
) -> Result<CaptureStatus, AetherError> {
    set_channel_lock_impl(channel, interface_name, state.inner()).await
}

/// Stop any active capture held in `CaptureState`.
pub fn cleanup_state(state: &CaptureState) {
    if let Ok(mut guard) = state.0.lock() {
        if let Some(mut handle) = guard.take() {
            handle.stop();
        }
    }
}

/// Stop any active capture on app shutdown so child threads terminate cleanly.
pub fn cleanup_on_exit(app_handle: &tauri::AppHandle) {
    if let Some(state) = app_handle.try_state::<CaptureState>() {
        cleanup_state(state.inner());
    }
}
