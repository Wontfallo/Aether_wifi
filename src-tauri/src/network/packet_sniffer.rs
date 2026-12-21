//! Packet sniffer — captures and parses raw 802.11 Beacon frames.
//!
//! This module uses libpcap to open a monitor-mode wireless interface
//! and captures raw 802.11 frames. It specifically targets Beacon frames
//! (management type 0, subtype 8) and extracts:
//!   - BSSID (from the 802.11 MAC header)
//!   - SSID  (from the SSID Information Element, Tag 0)
//!   - Channel (from DS Parameter Set IE Tag 3, or radiotap frequency)
//!   - RSSI  (Antenna Signal dBm from the Radiotap header)
//!
//! # Frame Structure (captured in monitor mode with Radiotap)
//!
//! ```text
//! ┌──────────────────────────────────────────────────┐
//! │  Radiotap Header (variable length)               │
//! │  ├─ version: u8 (always 0)                       │
//! │  ├─ pad:     u8                                  │
//! │  ├─ length:  u16 LE  ← total radiotap length     │
//! │  ├─ present: u32 LE  ← bitmask of fields         │
//! │  └─ fields:  [varies by present flags]           │
//! ├──────────────────────────────────────────────────┤
//! │  802.11 MAC Header (24 bytes for mgmt frames)    │
//! │  ├─ Frame Control:   2 bytes                     │
//! │  ├─ Duration/ID:     2 bytes                     │
//! │  ├─ Address 1 (DA):  6 bytes  ← broadcast        │
//! │  ├─ Address 2 (SA):  6 bytes  ← BSSID            │
//! │  ├─ Address 3:       6 bytes  ← BSSID            │
//! │  └─ Sequence Ctrl:   2 bytes                     │
//! ├──────────────────────────────────────────────────┤
//! │  Beacon Frame Body                               │
//! │  ├─ Timestamp:       8 bytes                     │
//! │  ├─ Beacon Interval: 2 bytes                     │
//! │  ├─ Capability Info: 2 bytes                     │
//! │  └─ Tagged Parameters (IEs):                     │
//! │     ├─ Tag 0: SSID                               │
//! │     ├─ Tag 3: DS Parameter Set (channel)         │
//! │     └─ ...                                       │
//! └──────────────────────────────────────────────────┘
//! ```

use byteorder::{LittleEndian, ReadBytesExt};
use log::{debug, error, info, trace, warn};
use std::collections::HashSet;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
use super::interface_scanner::InterfaceScanner;
use super::types::BeaconFrame;

// ─────────────────────────────────────────────────
// Constants: 802.11 Frame Control
// ─────────────────────────────────────────────────

/// 802.11 Management frame type (bits 2-3 of Frame Control byte 0).
const FRAME_TYPE_MGMT: u8 = 0;

/// 802.11 Control frame type.
const FRAME_TYPE_CTRL: u8 = 1;

/// 802.11 Data frame type.
const FRAME_TYPE_DATA: u8 = 2;

/// Probe Response subtype (bits 4-7 of Frame Control byte 0).
const FRAME_SUBTYPE_PROBE_RESP: u8 = 5;

/// Beacon subtype value (bits 4-7 of Frame Control byte 0).
const FRAME_SUBTYPE_BEACON: u8 = 8;

/// Size of the 802.11 Management frame MAC header (bytes).
const MGMT_MAC_HEADER_LEN: usize = 24;

/// Beacon frame body fixed fields: timestamp (8) + interval (2) + capability (2).
const BEACON_FIXED_FIELDS_LEN: usize = 12;

/// Parsed telemetry for ANY raw 802.11 frame (Management, Control, or Data).
/// Powers both live RF spectrum/waterfall synthesis and per-AP traffic & client tracking.
#[derive(Debug, Clone)]
pub struct RawFrameObservation {
    pub frequency_mhz: u16,
    pub channel: u8,
    pub rssi: i8,
    pub noise_dbm: Option<i8>,
    pub frame_type: u8,
    pub packet_len: u32,
    pub bssid: Option<String>,
    pub client_mac: Option<String>,
    pub beacon: Option<BeaconFrame>,
}

// ─────────────────────────────────────────────────
// Constants: Radiotap Present Flag Bits
// ─────────────────────────────────────────────────

/// Bit positions in the radiotap `present` bitmask.
#[allow(dead_code)]
const RT_TSFT: u32 = 0;
#[allow(dead_code)]
const RT_FLAGS: u32 = 1;
#[allow(dead_code)]
const RT_RATE: u32 = 2;
const RT_CHANNEL: u32 = 3;
#[allow(dead_code)]
const RT_FHSS: u32 = 4;
const RT_DBM_ANTSIGNAL: u32 = 5;
#[allow(dead_code)]
const RT_DBM_ANTNOISE: u32 = 6;
#[allow(dead_code)]
const RT_LOCK_QUALITY: u32 = 7;
#[allow(dead_code)]
const RT_TX_ATTENUATION: u32 = 8;
#[allow(dead_code)]
const RT_DB_TX_ATTENUATION: u32 = 9;
#[allow(dead_code)]
const RT_DBM_TX_POWER: u32 = 10;
#[allow(dead_code)]
const RT_ANTENNA: u32 = 11;
#[allow(dead_code)]
const RT_DB_ANTSIGNAL: u32 = 12;
#[allow(dead_code)]
const RT_DB_ANTNOISE: u32 = 13;
// Bit 31: extension flag (another 32-bit present word follows)
const RT_EXT: u32 = 31;

/// Radiotap field sizes and natural alignment requirements.
/// Format: (size_in_bytes, alignment)
///
/// Source: http://www.radiotap.org/ — field definitions
const RT_FIELD_INFO: [(usize, usize); 14] = [
    (8, 8), // 0: TSFT         — u64, align 8
    (1, 1), // 1: Flags        — u8,  align 1
    (1, 1), // 2: Rate         — u8,  align 1
    (4, 2), // 3: Channel      — u16 freq + u16 flags, align 2
    (2, 2), // 4: FHSS         — u16, align 2
    (1, 1), // 5: dBm Signal   — i8,  align 1
    (1, 1), // 6: dBm Noise    — i8,  align 1
    (2, 2), // 7: Lock Quality — u16, align 2
    (2, 2), // 8: TX Atten     — u16, align 2
    (2, 2), // 9: dB TX Atten  — u16, align 2
    (1, 1), // 10: dBm TX Pwr  — i8,  align 1
    (1, 1), // 11: Antenna     — u8,  align 1
    (1, 1), // 12: dB Signal   — u8,  align 1
    (1, 1), // 13: dB Noise    — u8,  align 1
];

// ─────────────────────────────────────────────────
// Public API
// ─────────────────────────────────────────────────

/// Handle for controlling an active capture session.
/// When `stop()` is called, the capture, hopper, and emitter threads exit cleanly.
pub struct CaptureHandle {
    interface_name: String,
    stop_flag: Arc<AtomicBool>,
    channel_lock: Arc<AtomicU16>,
    active_channel: Arc<AtomicU16>,
    thread: Option<std::thread::JoinHandle<()>>,
    hopper_thread: Option<std::thread::JoinHandle<()>>,
    aux_thread: Option<std::thread::JoinHandle<()>>,
}

impl CaptureHandle {
    /// Signal all capture threads to stop and wait for them to exit.
    pub fn stop(&mut self) {
        info!("Stopping capture on '{}'...", self.interface_name);
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.hopper_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.aux_thread.take() {
            let _ = handle.join();
        }
        info!("Capture stopped on '{}'.", self.interface_name);
    }

    /// Attach an auxiliary worker thread (e.g. IPC batch emitter) to be joined on stop.
    pub fn set_aux_thread(&mut self, handle: std::thread::JoinHandle<()>) {
        self.aux_thread = Some(handle);
    }

    /// Clone of the shared stop flag for auxiliary worker threads.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop_flag)
    }

    /// Check whether the capture is still running.
    pub fn is_active(&self) -> bool {
        !self.stop_flag.load(Ordering::SeqCst)
    }

    /// Interface name associated with this capture session.
    pub fn interface_name(&self) -> &str {
        &self.interface_name
    }

    /// Lock the radio to a specific channel (`Some(ch)`), or unlock to Auto-Hop (`None` / `Some(0)`).
    pub fn set_channel_lock(&self, channel: Option<u16>) {
        self.channel_lock
            .store(channel.unwrap_or(0), Ordering::SeqCst);
    }

    /// Return the active channel lock, or `None` if auto-hopping.
    pub fn channel_lock(&self) -> Option<u16> {
        let ch = self.channel_lock.load(Ordering::SeqCst);
        if ch == 0 {
            None
        } else {
            Some(ch)
        }
    }

    /// Return the channel currently tuned by the hopper/lock (`0` if unknown).
    pub fn current_channel(&self) -> u16 {
        self.active_channel.load(Ordering::Relaxed)
    }
}

/// Start capturing beacon frames on the specified monitor-mode interface.
///
/// The capture runs in a background thread. Parsed [`BeaconFrame`] payloads
/// are sent to the provided callback.
///
/// Returns a [`CaptureHandle`] that can be used to stop the capture.
pub fn start_capture<F>(
    interface_name: &str,
    on_beacon: F,
) -> Result<CaptureHandle, crate::error::AetherError>
where
    F: Fn(BeaconFrame) + Send + 'static,
{
    let channel_lock = Arc::new(AtomicU16::new(0));
    let active_channel = Arc::new(AtomicU16::new(0));
    start_capture_managed(
        interface_name,
        channel_lock,
        active_channel,
        on_beacon,
        |_| {},
    )
}

/// Start a managed capture emitting only parsed Beacon/Probe-Response frames.
#[allow(dead_code)]
pub fn start_capture_managed<F, E>(
    interface_name: &str,
    channel_lock: Arc<AtomicU16>,
    active_channel: Arc<AtomicU16>,
    on_beacon: F,
    on_exit: E,
) -> Result<CaptureHandle, crate::error::AetherError>
where
    F: Fn(BeaconFrame) + Send + 'static,
    E: FnOnce(Option<String>) + Send + 'static,
{
    start_capture_raw(
        interface_name,
        channel_lock,
        active_channel,
        move |obs| {
            if let Some(beacon) = obs.beacon {
                on_beacon(beacon);
            }
        },
        on_exit,
    )
}

/// Start a managed capture emitting [`RawFrameObservation`] for EVERY 802.11 frame
/// (Management, Control, and Data) to feed live RF spectrum, waterfall, and AP telemetry.
pub fn start_capture_raw<F, E>(
    interface_name: &str,
    channel_lock: Arc<AtomicU16>,
    active_channel: Arc<AtomicU16>,
    on_frame: F,
    on_exit: E,
) -> Result<CaptureHandle, crate::error::AetherError>
where
    F: Fn(RawFrameObservation) + Send + 'static,
    E: FnOnce(Option<String>) + Send + 'static,
{
    info!("Opening pcap capture on interface '{}'...", interface_name);

    let make_inactive = || -> Result<pcap::Capture<pcap::Inactive>, crate::error::AetherError> {
        pcap::Capture::from_device(interface_name)
            .map_err(|e| {
                crate::error::AetherError::CaptureError(format!(
                    "Failed to open device '{}': {}",
                    interface_name, e
                ))
            })
            .map(|c| {
                c.snaplen(65535)
                    .promisc(true)
                    .immediate_mode(true)
                    .timeout(100)
            })
    };

    #[cfg(not(windows))]
    let cap = {
        let with_rfmon = make_inactive()?.rfmon(true).open();
        match with_rfmon {
            Ok(c) => {
                info!("Opened capture with rfmon=true on '{}'", interface_name);
                c
            }
            Err(rfmon_err) => {
                warn!(
                    "rfmon(true) failed on '{}': {}. Trying without rfmon \
                     (interface may already be in monitor mode).",
                    interface_name, rfmon_err
                );
                make_inactive()?.open().map_err(|e| {
                    crate::error::AetherError::CaptureError(format!(
                        "Failed to activate capture on '{}': {}. \
                         Ensure the interface is in monitor mode and you have root/sudo privileges.",
                        interface_name, e
                    ))
                })?
            }
        }
    };

    #[cfg(windows)]
    let cap = make_inactive()?.open().map_err(|e| {
        crate::error::AetherError::CaptureError(format!(
            "Failed to activate capture on '{}': {}. \
             Ensure the interface is in monitor mode.",
            interface_name, e
        ))
    })?;

    // Switch to non-blocking mode so `next_packet()` NEVER stalls indefinitely
    // on an idle or disconnected USB adapter, keeping stop() instant.
    let cap = match cap.setnonblock() {
        Ok(nonblock_cap) => {
            debug!("Capture on '{}' set to non-blocking mode", interface_name);
            nonblock_cap
        }
        Err(e) => {
            warn!(
                "Could not set non-blocking mode on '{}' ({}); continuing with timeout.",
                interface_name, e
            );
            // Re-open without nonblock only if setnonblock consumed cap; pcap::setnonblock
            // returns Result<Capture<Active>, Error> consuming self, so surface cleanly.
            return Err(crate::error::AetherError::CaptureError(format!(
                "Failed to configure non-blocking capture on '{}': {}",
                interface_name, e
            )));
        }
    };

    info!(
        "Capture opened on '{}'. Datalink: {:?}",
        interface_name,
        cap.get_datalink()
    );

    let datalink = cap.get_datalink();
    if datalink != pcap::Linktype::IEEE802_11_RADIOTAP {
        warn!(
            "Expected IEEE802_11_RADIOTAP datalink, got {:?}. \
             Beacon parsing may fail.",
            datalink
        );
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_clone = stop_flag.clone();
    let iface_name = interface_name.to_string();

    let thread = std::thread::Builder::new()
        .name(format!("aether-capture-{}", interface_name))
        .spawn(move || {
            let fatal_err = capture_loop(cap, &iface_name, &stop_clone, on_frame);
            // Always signal stop so hopper + emitter threads exit immediately
            stop_clone.store(true, Ordering::SeqCst);
            on_exit(fatal_err);
        })
        .map_err(|e| {
            crate::error::AetherError::CaptureError(format!(
                "Failed to spawn capture thread: {}",
                e
            ))
        })?;

    let stop_clone2 = stop_flag.clone();
    let iface_name2 = interface_name.to_string();
    let lock_clone = Arc::clone(&channel_lock);
    let active_ch_clone = Arc::clone(&active_channel);

    let hopper_thread = std::thread::Builder::new()
        .name(format!("aether-hopper-{}", interface_name))
        .spawn(move || {
            hopper_loop(&iface_name2, &stop_clone2, &lock_clone, &active_ch_clone);
        })
        .ok();

    Ok(CaptureHandle {
        interface_name: interface_name.to_string(),
        stop_flag,
        channel_lock,
        active_channel,
        thread: Some(thread),
        hopper_thread,
        aux_thread: None,
    })
}

/// Set a wireless interface channel with a short timeout so a wedged driver never hangs.
pub fn tune_channel(interface_name: &str, channel: u16) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let ch_str = channel.to_string();
        InterfaceScanner::run_command_with_timeout(
            "iw",
            &["dev", interface_name, "set", "channel", &ch_str],
            Duration::from_millis(1500),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (interface_name, channel);
        Err("Channel tuning is only supported on Linux.".into())
    }
}

/// Channel hopper / channel-lock worker thread.
fn hopper_loop(
    iface_name: &str,
    stop_flag: &AtomicBool,
    channel_lock: &AtomicU16,
    active_channel: &AtomicU16,
) {
    // Prioritize primary non-overlapping 2.4 GHz + common 5 GHz channels, then fill remaining.
    const CHANNELS: &[u16] = &[
        1, 6, 11, 36, 40, 44, 48, 149, 153, 157, 161, 165, 2, 3, 4, 5, 7, 8, 9, 10, 52, 56, 60, 64,
        100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144,
    ];

    let mut unsupported: HashSet<u16> = HashSet::new();
    let mut idx = 0usize;
    let mut last_locked: u16 = 0;

    while !stop_flag.load(Ordering::Relaxed) {
        let locked = channel_lock.load(Ordering::SeqCst);
        if locked > 0 {
            if last_locked != locked {
                match tune_channel(iface_name, locked) {
                    Ok(()) => {
                        active_channel.store(locked, Ordering::Relaxed);
                        last_locked = locked;
                        debug!("Locked '{}' to channel {}", iface_name, locked);
                    }
                    Err(e) => {
                        warn!(
                            "Failed to lock '{}' to channel {}: {}",
                            iface_name, locked, e
                        );
                        last_locked = locked;
                    }
                }
            }
            // Sleep in short slices while watching for stop or channel change
            for _ in 0..4 {
                if stop_flag.load(Ordering::Relaxed)
                    || channel_lock.load(Ordering::SeqCst) != locked
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            continue;
        }

        last_locked = 0;

        // If every channel failed (e.g. driver refuses hopping), pause cleanly and re-check
        if unsupported.len() >= CHANNELS.len() {
            std::thread::sleep(Duration::from_millis(500));
            unsupported.clear();
            continue;
        }

        // Advance to next supported channel
        let mut attempts = 0;
        let mut chosen = None;
        while attempts < CHANNELS.len() {
            let candidate = CHANNELS[idx];
            idx = (idx + 1) % CHANNELS.len();
            attempts += 1;
            if !unsupported.contains(&candidate) {
                chosen = Some(candidate);
                break;
            }
        }

        let Some(channel) = chosen else {
            continue;
        };

        if tune_channel(iface_name, channel).is_ok() {
            active_channel.store(channel, Ordering::Relaxed);
        } else {
            // Skip unsupported channels (e.g. 5 GHz on 2.4 GHz-only dongles)
            unsupported.insert(channel);
            continue;
        }

        // Dwell ~250ms on each channel, checking stop_flag & channel_lock every 50ms
        for _ in 0..5 {
            if stop_flag.load(Ordering::Relaxed) || channel_lock.load(Ordering::SeqCst) != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

// ─────────────────────────────────────────────────
// Capture Loop
// ─────────────────────────────────────────────────

/// Main capture loop — runs in a dedicated thread.
/// Returns `Some(error_msg)` if capture aborted due to a fatal pcap error.
fn capture_loop<F>(
    mut cap: pcap::Capture<pcap::Active>,
    interface_name: &str,
    stop_flag: &AtomicBool,
    on_frame: F,
) -> Option<String>
where
    F: Fn(RawFrameObservation),
{
    info!("Capture loop started on '{}'", interface_name);

    let mut packet_count: u64 = 0;
    let mut beacon_count: u64 = 0;
    let mut fatal_error: Option<String> = None;

    while !stop_flag.load(Ordering::Relaxed) {
        match cap.next_packet() {
            Ok(packet) => {
                packet_count += 1;
                trace!("Packet #{}: {} bytes", packet_count, packet.data.len());

                if let Some(obs) = parse_raw_frame(packet.data) {
                    if let Some(ref beacon) = obs.beacon {
                        beacon_count += 1;
                        debug!(
                            "Beacon #{}: BSSID={} SSID=\"{}\" CH={} ({}MHz) RSSI={}dBm {} {}",
                            beacon_count,
                            beacon.bssid,
                            beacon.ssid,
                            beacon.channel,
                            beacon.channel_width_mhz,
                            beacon.rssi,
                            beacon.security,
                            beacon.wifi_standard
                        );
                    }
                    on_frame(obs);
                }
            }
            Err(pcap::Error::TimeoutExpired) | Err(pcap::Error::IoError(_)) => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(e) => {
                let msg = format!("Capture error on '{}': {}", interface_name, e);
                error!("{}. Stopping capture.", msg);
                fatal_error = Some(msg);
                break;
            }
        }
    }

    info!(
        "Capture loop ended on '{}'. Total packets: {}, Beacons: {}",
        interface_name, packet_count, beacon_count
    );

    fatal_error
}

// ─────────────────────────────────────────────────
// Frame Parsers
// ─────────────────────────────────────────────────

fn format_mac(bytes: &[u8]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
    )
}

/// Returns true if a 6-byte MAC is a valid non-zero unicast station address.
fn is_unicast_mac(bytes: &[u8]) -> bool {
    if bytes.len() < 6 {
        return false;
    }
    let is_multicast = (bytes[0] & 0x01) != 0;
    let is_zero = bytes.iter().all(|&b| b == 0);
    !is_multicast && !is_zero
}

/// Parse ANY raw Radiotap + 802.11 frame (Management, Control, or Data).
pub fn parse_raw_frame(data: &[u8]) -> Option<RawFrameObservation> {
    if data.len() < 8 {
        return None;
    }
    if data[0] != 0 {
        return None;
    }

    let rt_len = {
        let mut cursor = Cursor::new(&data[2..4]);
        cursor.read_u16::<LittleEndian>().ok()?
    } as usize;

    if rt_len < 8 || rt_len > data.len() {
        return None;
    }

    let present = {
        let mut cursor = Cursor::new(&data[4..8]);
        cursor.read_u32::<LittleEndian>().ok()?
    };

    let mut field_offset = 8_usize;
    let mut current_present = present;
    while current_present & (1 << RT_EXT) != 0 {
        if field_offset + 4 > rt_len {
            return None;
        }
        current_present = {
            let mut cursor = Cursor::new(&data[field_offset..field_offset + 4]);
            cursor.read_u32::<LittleEndian>().ok()?
        };
        field_offset += 4;
    }

    let (rssi_opt, frequency_opt, noise_dbm) =
        parse_radiotap_fields(data, present, field_offset, rt_len);

    let dot11_data = data.get(rt_len..)?;
    if dot11_data.len() < 2 {
        return None;
    }

    let fc0 = dot11_data[0];
    let fc1 = dot11_data[1];
    let frame_type = (fc0 >> 2) & 0x03;
    let frame_subtype = (fc0 >> 4) & 0x0F;

    let mut bssid: Option<String> = None;
    let mut client_mac: Option<String> = None;
    let mut beacon: Option<BeaconFrame> = None;

    match frame_type {
        FRAME_TYPE_MGMT if dot11_data.len() >= MGMT_MAC_HEADER_LEN => {
            let addr3 = &dot11_data[16..22];
            if is_unicast_mac(addr3) {
                bssid = Some(format_mac(addr3));
            }

            if frame_subtype == FRAME_SUBTYPE_BEACON || frame_subtype == FRAME_SUBTYPE_PROBE_RESP {
                beacon = parse_beacon_body(dot11_data, rssi_opt, frequency_opt, noise_dbm);
                if let Some(ref b) = beacon {
                    bssid = Some(b.bssid.clone());
                }
            } else {
                // Probe requests / Auth / Assoc: identify station if unicast
                let addr1 = &dot11_data[4..10];
                let addr2 = &dot11_data[10..16];
                if is_unicast_mac(addr2) && addr2 != addr3 {
                    client_mac = Some(format_mac(addr2));
                } else if is_unicast_mac(addr1) && addr1 != addr3 {
                    client_mac = Some(format_mac(addr1));
                }
            }
        }
        FRAME_TYPE_DATA if dot11_data.len() >= MGMT_MAC_HEADER_LEN => {
            let to_ds = (fc1 & 0x01) != 0;
            let from_ds = (fc1 & 0x02) != 0;
            let addr1 = &dot11_data[4..10];
            let addr2 = &dot11_data[10..16];
            match (to_ds, from_ds) {
                // AP -> STA
                (false, true) => {
                    if is_unicast_mac(addr2) {
                        bssid = Some(format_mac(addr2));
                    }
                    if is_unicast_mac(addr1) {
                        client_mac = Some(format_mac(addr1));
                    }
                }
                // STA -> AP
                (true, false) => {
                    if is_unicast_mac(addr1) {
                        bssid = Some(format_mac(addr1));
                    }
                    if is_unicast_mac(addr2) {
                        client_mac = Some(format_mac(addr2));
                    }
                }
                _ => {}
            }
        }
        FRAME_TYPE_CTRL => {}
        _ => {}
    }

    let channel = beacon
        .as_ref()
        .map(|b| b.channel)
        .unwrap_or_else(|| frequency_opt.map(freq_to_channel).unwrap_or(0));
    let frequency_mhz = beacon
        .as_ref()
        .map(|b| b.frequency_mhz)
        .or(frequency_opt)
        .unwrap_or_else(|| channel_to_freq(channel));

    // Skip frames that have neither beacon metadata nor valid RF signal/frequency
    if beacon.is_none() && (frequency_mhz == 0 || rssi_opt.is_none()) {
        return None;
    }

    Some(RawFrameObservation {
        frequency_mhz,
        channel,
        rssi: rssi_opt.unwrap_or(-100),
        noise_dbm,
        frame_type,
        packet_len: data.len() as u32,
        bssid,
        client_mac,
        beacon,
    })
}

/// Attempt to parse a raw captured packet as an 802.11 Beacon / Probe Response frame.
#[allow(dead_code)]
fn parse_beacon_frame(data: &[u8]) -> Option<BeaconFrame> {
    parse_raw_frame(data)?.beacon
}

/// Parse the 802.11 Beacon / Probe-Response header + fixed fields + Information Elements.
fn parse_beacon_body(
    dot11_data: &[u8],
    rssi: Option<i8>,
    frequency: Option<u16>,
    noise_dbm: Option<i8>,
) -> Option<BeaconFrame> {
    if dot11_data.len() < MGMT_MAC_HEADER_LEN + BEACON_FIXED_FIELDS_LEN {
        return None;
    }

    let bssid = format_mac(&dot11_data[10..16]);
    let body = &dot11_data[MGMT_MAC_HEADER_LEN..];

    // Fixed fields: Timestamp (8) + Beacon Interval (2) + Capability Info (2)
    let beacon_interval_tu = u16::from_le_bytes([body[8], body[9]]);
    let beacon_interval_ms = ((beacon_interval_tu as u32 * 1024) / 1000) as u16;
    let capability_info = u16::from_le_bytes([body[10], body[11]]);
    let privacy_bit = (capability_info & 0x0010) != 0;

    let tagged_params = &body[BEACON_FIXED_FIELDS_LEN..];
    let ie = parse_information_elements(tagged_params, privacy_bit);

    let channel = ie
        .channel
        .unwrap_or_else(|| frequency.map(freq_to_channel).unwrap_or(0));
    let frequency_mhz = frequency.unwrap_or_else(|| channel_to_freq(channel));

    // Resolve center channel for 40 / 80 / 160 MHz bonded channels
    let center_channel = if let Some(vht_center) = ie.vht_center_channel.filter(|&c| c > 0) {
        vht_center
    } else if ie.channel_width_mhz == 40 && channel > 0 {
        match ie.ht_sec_offset {
            1 => channel.saturating_add(2),
            3 => channel.saturating_sub(2),
            _ => channel,
        }
    } else {
        channel
    };

    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    Some(BeaconFrame {
        bssid,
        ssid: ie.ssid,
        channel,
        rssi: rssi.unwrap_or(-100),
        frequency_mhz,
        timestamp_ms,
        security: ie.security,
        channel_width_mhz: ie.channel_width_mhz,
        center_channel,
        wifi_standard: ie.wifi_standard,
        noise_dbm,
        beacon_interval_ms,
        data_frames: 0,
        total_bytes: 0,
        client_count: 0,
        clients: Vec::new(),
        wps: ie.wps,
    })
}

/// Walk the radiotap present flags and extract RSSI, frequency, and antenna noise floor.
fn parse_radiotap_fields(
    data: &[u8],
    present: u32,
    start_offset: usize,
    rt_len: usize,
) -> (Option<i8>, Option<u16>, Option<i8>) {
    let mut offset = start_offset;
    let mut rssi: Option<i8> = None;
    let mut frequency: Option<u16> = None;
    let mut noise: Option<i8> = None;

    for bit in 0..=6_u32 {
        if present & (1 << bit) == 0 {
            continue;
        }

        let (field_size, field_align) = RT_FIELD_INFO[bit as usize];
        let align_remainder = offset % field_align;
        if align_remainder != 0 {
            offset += field_align - align_remainder;
        }

        if offset + field_size > rt_len || offset + field_size > data.len() {
            break;
        }

        match bit {
            RT_CHANNEL => {
                let mut cursor = Cursor::new(&data[offset..offset + 2]);
                frequency = cursor.read_u16::<LittleEndian>().ok();
            }
            RT_DBM_ANTSIGNAL => {
                rssi = Some(data[offset] as i8);
            }
            RT_DBM_ANTNOISE => {
                noise = Some(data[offset] as i8);
            }
            _ => {}
        }

        offset += field_size;
    }

    (rssi, frequency, noise)
}

struct ParsedIeMetadata {
    ssid: String,
    channel: Option<u8>,
    security: String,
    wps: bool,
    channel_width_mhz: u16,
    ht_sec_offset: u8,
    vht_center_channel: Option<u8>,
    wifi_standard: String,
}

/// Parse RSN Information Element (Tag 48) AKM suites to classify WPA2 / WPA3 / Enterprise.
fn parse_rsn_akm(data: &[u8]) -> (bool, bool, bool) {
    // Minimum RSN: version(2) + group_cipher(4) + pairwise_count(2)
    if data.len() < 8 {
        return (true, false, false);
    }
    let pairwise_count = u16::from_le_bytes([data[6], data[7]]) as usize;
    let akm_offset = 8 + pairwise_count * 4;
    if akm_offset + 2 > data.len() {
        return (true, false, false);
    }

    let akm_count = u16::from_le_bytes([data[akm_offset], data[akm_offset + 1]]) as usize;
    let mut has_psk = false;
    let mut has_sae = false;
    let mut has_enterprise = false;

    for i in 0..akm_count {
        let pos = akm_offset + 2 + i * 4;
        if pos + 4 > data.len() {
            break;
        }
        // Standard IEEE 802.11 OUI 00:0F:AC
        if data[pos] == 0x00 && data[pos + 1] == 0x0F && data[pos + 2] == 0xAC {
            match data[pos + 3] {
                1 | 3 | 5 | 11 | 12 => has_enterprise = true,
                2 | 4 | 6 => has_psk = true,
                8 | 9 | 24 => has_sae = true,
                _ => {}
            }
        }
    }

    if !has_psk && !has_sae && !has_enterprise {
        has_psk = true;
    }
    (has_psk, has_sae, has_enterprise)
}

/// Parse all 802.11 Information Elements (Tagged Parameters) in a Beacon/Probe Response.
fn parse_information_elements(data: &[u8], privacy_bit: bool) -> ParsedIeMetadata {
    let mut ssid = String::new();
    let mut channel: Option<u8> = None;
    let mut has_rsn = false;
    let mut rsn_psk = false;
    let mut rsn_sae = false;
    let mut rsn_ent = false;
    let mut has_wpa1 = false;
    let mut has_wps = false;

    let mut has_ht = false;
    let mut has_vht = false;
    let mut has_he = false;
    let mut has_eht = false;

    let mut channel_width_mhz: u16 = 20;
    let mut ht_sec_offset: u8 = 0;
    let mut vht_center_channel: Option<u8> = None;

    let mut offset = 0;

    while offset + 2 <= data.len() {
        let tag_number = data[offset];
        let tag_length = data[offset + 1] as usize;
        offset += 2;

        if offset + tag_length > data.len() {
            break;
        }

        let tag_data = &data[offset..offset + tag_length];

        match tag_number {
            0 => {
                // SSID IE — filter all-null hidden SSIDs cleanly
                if !tag_data.is_empty() && !tag_data.iter().all(|&b| b == 0) {
                    ssid = String::from_utf8_lossy(tag_data)
                        .trim_end_matches('\0')
                        .to_string();
                }
            }
            3 => {
                if tag_length >= 1 {
                    channel = Some(tag_data[0]);
                }
            }
            45 => {
                has_ht = true;
            }
            48 => {
                has_rsn = true;
                let (psk, sae, ent) = parse_rsn_akm(tag_data);
                rsn_psk |= psk;
                rsn_sae |= sae;
                rsn_ent |= ent;
            }
            61 => {
                // HT Operation (802.11n)
                has_ht = true;
                if tag_length >= 2 {
                    if channel.is_none() && tag_data[0] > 0 {
                        channel = Some(tag_data[0]);
                    }
                    let sec_offset = tag_data[1] & 0x03;
                    if sec_offset == 1 || sec_offset == 3 {
                        ht_sec_offset = sec_offset;
                        if channel_width_mhz < 40 {
                            channel_width_mhz = 40;
                        }
                    }
                }
            }
            191 => {
                has_vht = true;
            }
            192 => {
                // VHT Operation (802.11ac)
                has_vht = true;
                if tag_length >= 2 {
                    match tag_data[0] {
                        1 => {
                            channel_width_mhz = 80;
                            vht_center_channel = Some(tag_data[1]);
                        }
                        2 | 3 => {
                            channel_width_mhz = 160;
                            vht_center_channel = Some(tag_data[1]);
                        }
                        _ => {}
                    }
                }
            }
            221 => {
                // Vendor Specific: Microsoft WPA1 OUI (00:50:F2:01) and
                // Wi-Fi Protected Setup IE (00:50:F2:04).
                if tag_length >= 4
                    && tag_data[0] == 0x00
                    && tag_data[1] == 0x50
                    && tag_data[2] == 0xF2
                {
                    if tag_data[3] == 0x01 {
                        has_wpa1 = true;
                    } else if tag_data[3] == 0x04 {
                        has_wps = true;
                    }
                }
            }
            255 => {
                // Element ID Extension (802.11ax / 802.11be)
                if tag_length >= 1 {
                    match tag_data[0] {
                        35 | 36 => has_he = true,
                        106 | 108 => has_eht = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        offset += tag_length;
    }

    let security = if has_rsn {
        if rsn_sae && rsn_psk {
            "WPA2/WPA3"
        } else if rsn_sae {
            "WPA3"
        } else if rsn_ent {
            "WPA2-Ent"
        } else {
            "WPA2"
        }
    } else if has_wpa1 {
        "WPA"
    } else if privacy_bit {
        "WEP"
    } else {
        "Open"
    }
    .to_string();

    let wifi_standard = if has_eht {
        "Wi-Fi 7"
    } else if has_he {
        "Wi-Fi 6"
    } else if has_vht {
        "Wi-Fi 5"
    } else if has_ht {
        "Wi-Fi 4"
    } else {
        "802.11a/g"
    }
    .to_string();

    ParsedIeMetadata {
        ssid,
        channel,
        security,
        wps: has_wps,
        channel_width_mhz,
        ht_sec_offset,
        vht_center_channel,
        wifi_standard,
    }
}

// ─────────────────────────────────────────────────
// Frequency ↔ Channel Conversion
// ─────────────────────────────────────────────────

/// Convert a WiFi frequency (MHz) to a channel number.
///
/// Covers 2.4 GHz (channels 1–14), 5 GHz (channels 36–177), and 6 GHz (channels 1–233).
fn freq_to_channel(freq: u16) -> u8 {
    match freq {
        // 2.4 GHz band: channels 1–13
        2412..=2472 => ((freq - 2407) / 5) as u8,
        // Channel 14 (Japan only)
        2484 => 14,
        // 5 GHz band (UNII-1 through UNII-4)
        5180..=5885 => ((freq - 5000) / 5) as u8,
        // 6 GHz band (Wi-Fi 6E / 7)
        5955..=7115 => ((freq - 5950) / 5) as u8,
        _ => 0, // Unknown
    }
}

/// Convert a WiFi channel number to frequency (MHz).
fn channel_to_freq(channel: u8) -> u16 {
    match channel {
        1..=13 => 2407 + (channel as u16) * 5,
        14 => 2484,
        36..=177 => 5000 + (channel as u16) * 5,
        _ => 0,
    }
}

// ─────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freq_to_channel_2_4ghz() {
        assert_eq!(freq_to_channel(2412), 1);
        assert_eq!(freq_to_channel(2437), 6);
        assert_eq!(freq_to_channel(2462), 11);
        assert_eq!(freq_to_channel(2472), 13);
        assert_eq!(freq_to_channel(2484), 14);
    }

    #[test]
    fn freq_to_channel_5ghz() {
        assert_eq!(freq_to_channel(5180), 36);
        assert_eq!(freq_to_channel(5200), 40);
        assert_eq!(freq_to_channel(5745), 149);
        assert_eq!(freq_to_channel(5885), 177);
    }

    #[test]
    fn freq_to_channel_6ghz() {
        assert_eq!(freq_to_channel(5955), 1);
        assert_eq!(freq_to_channel(6135), 37);
        assert_eq!(freq_to_channel(7115), 233);
    }

    #[test]
    fn channel_to_freq_roundtrip() {
        for ch in 1..=13 {
            assert_eq!(freq_to_channel(channel_to_freq(ch)), ch);
        }
        assert_eq!(freq_to_channel(channel_to_freq(14)), 14);
        for ch in [36, 40, 44, 48, 52, 56, 60, 64, 149, 153, 157, 161, 165] {
            assert_eq!(freq_to_channel(channel_to_freq(ch)), ch);
        }
    }

    /// Construct a synthetic Beacon frame with Radiotap header and verify parsing.
    #[test]
    fn parse_synthetic_beacon() {
        // ── Build Radiotap Header ──
        // Present flags: TSFT(0) | Flags(1) | Rate(2) | Channel(3) | dBm_Signal(5)
        let present: u32 = (1 << RT_TSFT)
            | (1 << RT_FLAGS)
            | (1 << RT_RATE)
            | (1 << RT_CHANNEL)
            | (1 << RT_DBM_ANTSIGNAL);

        let mut packet: Vec<u8> = Vec::new();
        // Radiotap header
        packet.push(0); // version
        packet.push(0); // pad
                        // header length (will fill later)
        packet.push(0);
        packet.push(0);
        // present flags (LE)
        packet.extend_from_slice(&present.to_le_bytes());

        // TSFT: 8 bytes, align 8 (already at offset 8, which is aligned)
        packet.extend_from_slice(&[0u8; 8]);
        // Flags: 1 byte
        packet.push(0x00);
        // Rate: 1 byte
        packet.push(0x02); // 1 Mbps
                           // Channel: 4 bytes (freq LE + flags LE), align 2 → already aligned at 18
        let freq: u16 = 2437; // Channel 6
        packet.extend_from_slice(&freq.to_le_bytes());
        packet.extend_from_slice(&[0x00, 0x00]); // channel flags
                                                 // dBm Antenna Signal: 1 byte (i8, signed) → -45 dBm
        packet.push((-45i8) as u8);

        // Pad to make rt_len predictable
        let rt_len = packet.len() as u16;
        packet[2] = (rt_len & 0xFF) as u8;
        packet[3] = ((rt_len >> 8) & 0xFF) as u8;

        // ── Build 802.11 Beacon MAC Header (24 bytes) ──
        // Frame Control: Type=0 (Mgmt), Subtype=8 (Beacon)
        // FC byte 0: (subtype << 4) | (type << 2) | version = (8 << 4) | 0 | 0 = 0x80
        packet.push(0x80); // FC byte 0
        packet.push(0x00); // FC byte 1

        // Duration
        packet.extend_from_slice(&[0x00, 0x00]);

        // Address 1 (DA): Broadcast
        packet.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);

        // Address 2 (SA = BSSID)
        let bssid = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        packet.extend_from_slice(&bssid);

        // Address 3 (BSSID again)
        packet.extend_from_slice(&bssid);

        // Sequence Control
        packet.extend_from_slice(&[0x00, 0x00]);

        // ── Build Beacon Frame Body ──
        // Timestamp: 8 bytes
        packet.extend_from_slice(&[0u8; 8]);
        // Beacon Interval: 2 bytes (100 TU = ~102.4ms)
        packet.extend_from_slice(&[0x64, 0x00]);
        // Capability Info: 2 bytes
        packet.extend_from_slice(&[0x31, 0x04]);

        // ── Tagged Parameters (IEs) ──
        // Tag 0: SSID = "TestNet"
        let ssid_bytes = b"TestNet";
        packet.push(0); // tag number
        packet.push(ssid_bytes.len() as u8); // tag length
        packet.extend_from_slice(ssid_bytes);

        // Tag 3: DS Parameter Set (Channel 6)
        packet.push(3); // tag number
        packet.push(1); // tag length
        packet.push(6); // channel number

        // ── Parse ──
        let beacon = parse_beacon_frame(&packet).expect("Should parse as a valid beacon");

        assert_eq!(beacon.bssid, "AA:BB:CC:DD:EE:FF");
        assert_eq!(beacon.ssid, "TestNet");
        assert_eq!(beacon.channel, 6);
        assert_eq!(beacon.rssi, -45);
        assert_eq!(beacon.frequency_mhz, 2437);
    }

    #[test]
    fn non_beacon_frame_returns_none() {
        // Build a minimal radiotap + non-beacon frame (Type=0, Subtype=0 = Association Request)
        let mut packet: Vec<u8> = Vec::new();
        // Radiotap header (minimal: 8 bytes, no present fields)
        packet.push(0); // version
        packet.push(0); // pad
        packet.extend_from_slice(&8u16.to_le_bytes()); // length = 8
        packet.extend_from_slice(&0u32.to_le_bytes()); // present = 0 (no fields)

        // 802.11 MAC header with Subtype=0 (not beacon)
        packet.push(0x00); // FC byte 0: subtype=0, type=0
        packet.push(0x00);
        packet.extend_from_slice(&[0u8; 22]); // Rest of MAC header

        assert!(parse_beacon_frame(&packet).is_none());
    }

    #[test]
    fn hidden_ssid_parsed() {
        // Build a beacon with zero-length SSID (hidden network)
        let mut packet: Vec<u8> = Vec::new();
        // Minimal radiotap header
        packet.push(0);
        packet.push(0);
        packet.extend_from_slice(&8u16.to_le_bytes());
        packet.extend_from_slice(&0u32.to_le_bytes());

        // 802.11 Beacon header
        packet.push(0x80); // FC: beacon
        packet.push(0x00);
        packet.extend_from_slice(&[0x00; 2]); // Duration
        packet.extend_from_slice(&[0xFF; 6]); // DA
        packet.extend_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66]); // BSSID
        packet.extend_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66]); // BSSID
        packet.extend_from_slice(&[0x00; 2]); // Seq ctrl

        // Beacon body fixed fields
        packet.extend_from_slice(&[0u8; 12]);

        // Tag 0: SSID with length 0 (hidden)
        packet.push(0);
        packet.push(0);

        // Tag 3: DS Parameter Set, channel 11
        packet.push(3);
        packet.push(1);
        packet.push(11);

        let beacon = parse_beacon_frame(&packet).expect("Should parse hidden-SSID beacon");
        assert_eq!(beacon.ssid, "");
        assert_eq!(beacon.channel, 11);
        assert_eq!(beacon.bssid, "11:22:33:44:55:66");
    }

    #[test]
    fn radiotap_alignment_with_gaps() {
        // Test that alignment padding is handled correctly.
        // Present: Flags(1) | Channel(3) | dBm_Signal(5)  (no TSFT, no Rate)
        let present: u32 = (1 << RT_FLAGS) | (1 << RT_CHANNEL) | (1 << RT_DBM_ANTSIGNAL);

        let mut radiotap: Vec<u8> = Vec::new();
        radiotap.push(0); // version
        radiotap.push(0); // pad
        radiotap.push(0); // length placeholder
        radiotap.push(0);
        radiotap.extend_from_slice(&present.to_le_bytes());

        // Offset 8: Flags (1 byte, align 1)
        radiotap.push(0x00);
        // Offset 9: Channel needs align 2 → pad to offset 10
        //   (no Rate present, so Channel comes right after Flags)
        radiotap.push(0x00); // alignment padding
                             // Offset 10: Channel freq (2437 = channel 6)
        let freq: u16 = 2437;
        radiotap.extend_from_slice(&freq.to_le_bytes());
        radiotap.extend_from_slice(&[0x00, 0x00]); // channel flags
                                                   // Offset 14: dBm Signal (no FHSS, so straight after Channel)
        radiotap.push((-72i8) as u8);

        let rt_len = radiotap.len() as u16;
        radiotap[2] = (rt_len & 0xFF) as u8;
        radiotap[3] = ((rt_len >> 8) & 0xFF) as u8;

        let (rssi, frequency, noise) =
            parse_radiotap_fields(&radiotap, present, 8, rt_len as usize);

        assert_eq!(rssi, Some(-72));
        assert_eq!(frequency, Some(2437));
        assert_eq!(noise, None);
    }

    #[test]
    fn parses_wpa3_vht80_he_beacon_metadata() {
        let present: u32 = (1 << RT_CHANNEL) | (1 << RT_DBM_ANTSIGNAL) | (1 << RT_DBM_ANTNOISE);
        let mut packet: Vec<u8> = vec![0, 0, 0, 0];
        packet.extend_from_slice(&present.to_le_bytes());
        packet.extend_from_slice(&5180u16.to_le_bytes()); // CH 36
        packet.extend_from_slice(&[0x00, 0x00]);
        packet.push((-52i8) as u8); // signal
        packet.push((-95i8) as u8); // noise
        let rt_len = packet.len() as u16;
        packet[2] = (rt_len & 0xFF) as u8;
        packet[3] = ((rt_len >> 8) & 0xFF) as u8;

        // Beacon header
        packet.extend_from_slice(&[0x80, 0x00, 0x00, 0x00]);
        packet.extend_from_slice(&[0xFF; 6]);
        let bssid = [0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02];
        packet.extend_from_slice(&bssid);
        packet.extend_from_slice(&bssid);
        packet.extend_from_slice(&[0x00, 0x00]);
        // Body: timestamp(8) + interval(100 TU) + cap(privacy bit 0x0010)
        packet.extend_from_slice(&[0u8; 8]);
        packet.extend_from_slice(&100u16.to_le_bytes());
        packet.extend_from_slice(&0x0431u16.to_le_bytes());

        // Tag 0: SSID
        let ssid = b"Studio6G";
        packet.push(0);
        packet.push(ssid.len() as u8);
        packet.extend_from_slice(ssid);

        // Tag 48: RSN with PSK + SAE (WPA2/WPA3)
        let rsn: Vec<u8> = vec![
            0x01, 0x00, // version
            0x00, 0x0F, 0xAC, 0x04, // group cipher CCMP
            0x01, 0x00, // 1 pairwise
            0x00, 0x0F, 0xAC, 0x04, // CCMP
            0x02, 0x00, // 2 AKMs
            0x00, 0x0F, 0xAC, 0x02, // PSK
            0x00, 0x0F, 0xAC, 0x08, // SAE
        ];
        packet.push(48);
        packet.push(rsn.len() as u8);
        packet.extend_from_slice(&rsn);

        // Tag 192: VHT Operation (80 MHz, center channel 42)
        packet.extend_from_slice(&[192, 5, 1, 42, 0, 0, 0]);

        // Tag 255 ext 35: HE Capabilities (Wi-Fi 6)
        packet.extend_from_slice(&[255, 4, 35, 0, 0, 0]);

        let beacon = parse_beacon_frame(&packet).expect("valid enriched beacon");
        assert_eq!(beacon.ssid, "Studio6G");
        assert_eq!(beacon.channel, 36);
        assert_eq!(beacon.center_channel, 42);
        assert_eq!(beacon.channel_width_mhz, 80);
        assert_eq!(beacon.security, "WPA2/WPA3");
        assert_eq!(beacon.wifi_standard, "Wi-Fi 6");
        assert_eq!(beacon.noise_dbm, Some(-95));
        assert_eq!(beacon.beacon_interval_ms, 102);
        assert!(!beacon.wps);
    }

    #[test]
    fn detects_wps_vendor_ie_in_beacon() {
        let mut packet: Vec<u8> = Vec::new();
        // Minimal radiotap header
        packet.push(0);
        packet.push(0);
        packet.extend_from_slice(&8u16.to_le_bytes());
        packet.extend_from_slice(&0u32.to_le_bytes());

        // Beacon header for AA:BB:CC:DD:EE:FF
        packet.extend_from_slice(&[0x80, 0x00, 0x00, 0x00]);
        packet.extend_from_slice(&[0xFF; 6]);
        let bssid = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        packet.extend_from_slice(&bssid);
        packet.extend_from_slice(&bssid);
        packet.extend_from_slice(&[0x00, 0x00]);
        // Fixed fields: timestamp, interval, capability (privacy + ESS)
        packet.extend_from_slice(&[0u8; 8]);
        packet.extend_from_slice(&100u16.to_le_bytes());
        packet.extend_from_slice(&0x0411u16.to_le_bytes());

        // Tag 0: SSID "WpsNet"
        let ssid = b"WpsNet";
        packet.push(0);
        packet.push(ssid.len() as u8);
        packet.extend_from_slice(ssid);

        // Tag 48: RSN PSK
        let rsn: Vec<u8> = vec![
            0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01,
            0x00, 0x00, 0x0F, 0xAC, 0x02,
        ];
        packet.push(48);
        packet.push(rsn.len() as u8);
        packet.extend_from_slice(&rsn);

        // Tag 221: WPS vendor IE (00:50:F2:04)
        packet.extend_from_slice(&[221, 4, 0x00, 0x50, 0xF2, 0x04]);

        let beacon = parse_beacon_frame(&packet).expect("valid WPS beacon");
        assert_eq!(beacon.ssid, "WpsNet");
        assert_eq!(beacon.security, "WPA2");
        assert!(beacon.wps);
    }

    #[test]
    fn parses_raw_data_frame_for_spectrum_and_client_tracking() {
        let present: u32 = (1 << RT_CHANNEL) | (1 << RT_DBM_ANTSIGNAL);
        let mut packet: Vec<u8> = vec![0, 0, 0, 0];
        packet.extend_from_slice(&present.to_le_bytes());
        packet.extend_from_slice(&2437u16.to_le_bytes()); // CH 6
        packet.extend_from_slice(&[0x00, 0x00]);
        packet.push((-61i8) as u8);
        let rt_len = packet.len() as u16;
        packet[2] = (rt_len & 0xFF) as u8;
        packet[3] = ((rt_len >> 8) & 0xFF) as u8;

        // Data frame: type=2 (0x08), QoS subtype=8 (0x88), ToDS=1 FromDS=0 (fc1=0x01)
        packet.push(0x88);
        packet.push(0x01);
        packet.extend_from_slice(&[0x00, 0x00]); // duration
        let ap_bssid = [0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33];
        let client_sta = [0x02, 0x44, 0x55, 0x66, 0x77, 0x88];
        packet.extend_from_slice(&ap_bssid); // Addr1 = BSSID (ToDS)
        packet.extend_from_slice(&client_sta); // Addr2 = Client STA
        packet.extend_from_slice(&[0xCC; 6]); // Addr3 = DA
        packet.extend_from_slice(&[0x00, 0x00]); // seq ctrl
        packet.extend_from_slice(&[0xAB; 64]); // payload

        let obs = parse_raw_frame(&packet).expect("should parse raw data frame");
        assert!(obs.beacon.is_none());
        assert_eq!(obs.frame_type, FRAME_TYPE_DATA);
        assert_eq!(obs.frequency_mhz, 2437);
        assert_eq!(obs.channel, 6);
        assert_eq!(obs.rssi, -61);
        assert_eq!(obs.bssid.as_deref(), Some("AA:BB:CC:11:22:33"));
        assert_eq!(obs.client_mac.as_deref(), Some("02:44:55:66:77:88"));
    }
}
