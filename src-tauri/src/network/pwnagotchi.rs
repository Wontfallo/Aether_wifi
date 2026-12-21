//! Pwnagotchi mode — a port of the jayofelony/pwnagotchi v2.9.2 playbook
//! (the actively maintained firmware in use today).
//!
//! Upstream playbook (`pwnagotchi/agent.py` + `pwnagotchi/defaults.toml`):
//! - Recon while hopping channels; every epoch picks populated channels and
//!   waits `recon_time` (default 30s) / `hop_recon_time` (10s after a deauth)
//!   / `min_recon_time` (5s after an association).
//! - `personality.associate = true`: send association requests to APs to make
//!   them leak a PMKID in their first EAPOL-Key message (no client needed).
//! - `personality.deauth = true`: deauthenticate connected stations (throttled
//!   0.9s) to force a reconnection and sniff the 4-way handshake.
//! - Passive sniffing: while hopping channels, record any handshakes/PMKIDs
//!   that happen to occur, including for whitelisted networks.
//! - Whitelist: never actively interact with whitelisted APs/clients.
//! - `max_interactions = 3` per MAC; open networks are skipped; AP/STA TTLs
//!   and RSSI floor from `defaults.toml`.
//!
//! Rather than reimplementing 802.11 state machines in Rust, the radio work is
//! delegated to `hcxdumptool` 7.x, which natively implements all three
//! collection methods in one process:
//! - AP association attempts → client-less PMKID capture (`--associationmax`,
//!   default 100) — pwnagotchi's `wifi.assoc`.
//! - Client deauthentication / disassociation (enabled by default, reason 7)
//!   — pwnagotchi's `wifi.deauth`.
//! - Passive EAPOL sniffing across all supported frequencies (`-F`) while
//!   hopping (or an explicit channel list) — pwnagotchi's channel hopping +
//!   passive capture.
//! - Whitelist: hcxdumptool 7.x has no runtime AP filter list, so whitelisted
//!   BSSIDs are compiled into a BPF protection filter (`not wlan addr1/2/3`),
//!   removing them from hcxdumptool's view entirely so they are never
//!   association-attacked or deauthenticated.
//! - `active = false` switches to pure passive sniffing using hcxdumptool's
//!   passive flags (no association attempts, no disassociation/deauth,
//!   no probe responses, no M2 client attacks).
//!
//! Captures are written as pcapng and continuously converted with
//! `hcxpcapngtool` into a sidecar hashcat mode-22000 file, just like
//! pwnagotchi's handshake folder.

use crate::error::AetherError;
use crate::network::attack_suite::{sleep_until_or_stop, ManagedChild};
use crate::network::crack;
use crate::network::external_audit::{
    self, channel_spec, hex_decode_string, normalize_mac_hex, parse_wpa_hash_line, WpaHashLine,
};
use log::{debug, info, warn};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// Upstream defaults from pwnagotchi/defaults.toml (v2.9.2).
pub const PWN_RECON_TIME_SECS: u32 = 30;
pub const PWN_HOP_RECON_TIME_SECS: u32 = 10;
pub const PWN_MIN_RECON_TIME_SECS: u32 = 5;
pub const PWN_MAX_INTERACTIONS: u32 = 3;
pub const PWN_AP_TTL_SECS: u32 = 120;
pub const PWN_STA_TTL_SECS: u32 = 300;
pub const PWN_MIN_RSSI: i16 = -200;
pub const PWN_THROTTLE_ASSOC_MS: u64 = 400;
pub const PWN_THROTTLE_DEAUTH_MS: u64 = 900;

// Upstream faces from pwnagotchi/defaults.toml (ui.faces.*).
pub const PWN_FACE_AWAKE: &str = "(◕‿‿◕)";
pub const PWN_FACE_HAPPY: &str = "(•‿‿•)";
pub const PWN_FACE_INTENSE: &str = "(°▃▃°)";
pub const PWN_FACE_BORED: &str = "(-__-)";

fn default_active() -> bool {
    true
}

/// Configuration for a Pwnagotchi-style continuous collection session.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PwnagotchiConfig {
    pub interface: String,
    pub capture_path: String,
    pub hash_path: String,
    /// `true` = deauth + association/PMKID + passive sniff while hopping;
    /// `false` = pure passive sniffing (`--silent`, no transmissions).
    #[serde(default = "default_active")]
    pub active: bool,
    /// BSSIDs (or MAC-like strings) to protect from active attacks while still
    /// passively capturing their handshakes.
    #[serde(default)]
    pub whitelist_bssids: Vec<String>,
    /// Fixed channel list; empty = all supported frequencies (`-F`).
    #[serde(default)]
    pub channels: Vec<u16>,
    /// Dwell time per frequency (`-t`, hcxdumptool requires >= 2s), default 5s = pwnagotchi `min_recon_time`.
    #[serde(default)]
    pub channel_dwell_secs: Option<u32>,
    /// Epoch length reported to the UI, default 30s = `personality.recon_time`.
    #[serde(default)]
    pub recon_time_secs: Option<u32>,
    #[serde(default)]
    pub probe_interval_ms: Option<u64>,
}

/// Live status emitted via the `"pwnagotchi-status"` event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PwnagotchiStatus {
    pub running: bool,
    /// setup | running | restarting | complete | stopped | error
    pub phase: String,
    pub message: String,
    pub epoch: u32,
    pub elapsed_secs: u64,
    /// active | passive
    pub mode: String,
    pub mood: String,
    pub face: String,
    pub hashes_count: u32,
    pub handshakes_count: u32,
    pub pmkids_count: u32,
    pub bssids_count: u32,
    pub captured_bytes: u64,
    pub whitelist_count: u32,
    pub parts: u32,
    pub capture_path: Option<String>,
    pub hash_path: Option<String>,
    pub last_pmkid: Option<String>,
    pub last_bssid: Option<String>,
    pub last_essid: Option<String>,
    pub last_event: Option<String>,
}

impl PwnagotchiStatus {
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            running: false,
            phase: "error".into(),
            message: message.into(),
            epoch: 0,
            elapsed_secs: 0,
            mode: "active".into(),
            mood: "sad".into(),
            face: "(╥☁╥ )".into(),
            hashes_count: 0,
            handshakes_count: 0,
            pmkids_count: 0,
            bssids_count: 0,
            captured_bytes: 0,
            whitelist_count: 0,
            parts: 0,
            capture_path: None,
            hash_path: None,
            last_pmkid: None,
            last_bssid: None,
            last_essid: None,
            last_event: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PwnagotchiOutcome {
    pub stopped: bool,
    pub error: Option<String>,
    pub capture_path: Option<String>,
    pub hash_path: Option<String>,
    pub hashes: Vec<WpaHashLine>,
    pub elapsed: Duration,
    pub parts: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PwnagotchiSpec {
    pub interface: String,
    pub output_capture: String,
    pub active: bool,
    pub channels: Vec<u16>,
    pub channel_dwell_secs: u32,
    /// Compiled BPF protection filter excluding whitelisted BSSIDs.
    pub bpf_file: Option<PathBuf>,
}

/// Build the hcxdumptool command line implementing the pwnagotchi playbook.
pub fn build_pwnagotchi_args(spec: &PwnagotchiSpec) -> Vec<String> {
    let mut args = vec![
        "-w".to_string(),
        spec.output_capture.clone(),
        "--rds=0".to_string(),
        "-i".to_string(),
        spec.interface.clone(),
    ];

    let channels: Vec<String> = spec
        .channels
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| channel_spec(c, None))
        .collect();
    if channels.is_empty() {
        // pwnagotchi `personality.channels = []` → hop all supported channels.
        args.push("-F".to_string());
    } else {
        args.push("-c".to_string());
        args.push(channels.join(","));
    }

    // Dwell time per frequency: pwnagotchi `min_recon_time` / `hop_recon_time`.
    // hcxdumptool rejects hold times below 2 seconds.
    args.push("-t".to_string());
    args.push(spec.channel_dwell_secs.clamp(2, 60).to_string());

    // Whitelist protection: compiled BPF filter that keeps whitelisted APs out
    // of hcxdumptool's view so it never association-attacks or disassociates them.
    if let Some(file) = &spec.bpf_file {
        args.push(format!("--bpf={}", file.display()));
    }

    if !spec.active {
        // Pure passive sniffing mode (valid hcxdumptool 7.x flags).
        args.extend(
            external_audit::HCXDUMPTOOL_PASSIVE_OPTIONS
                .iter()
                .map(|flag| flag.to_string()),
        );
    }
    // Active mode (defaults): AP association attempts for PMKID, client
    // deauth/disassociation to force handshakes, and passive EAPOL sniffing
    // while channel hopping.
    args
}

/// Build the pcap-filter expression protecting whitelisted BSSIDs from
/// hcxdumptool interaction (`not wlan addr1/2/3 <bssid>` for each MAC).
pub fn whitelist_bpf_expression(macs: &[String]) -> Option<String> {
    let mut clauses: Vec<String> = Vec::new();
    for raw in macs {
        let hex = normalize_mac_hex(raw)?;
        let mac = external_audit::format_mac_from_hex(&hex)?;
        clauses.push(format!(
            "not wlan addr1 {} and not wlan addr2 {} and not wlan addr3 {}",
            mac, mac, mac
        ));
    }
    if clauses.is_empty() {
        None
    } else {
        Some(clauses.join(" and "))
    }
}

/// Compile the whitelist into an hcxdumptool BPF protection filter file.
/// Returns `(bpf_path, protected_count, ignored_non_mac_count)`.
fn compile_whitelist_bpf(entries: &[String], dir: &Path) -> (Option<PathBuf>, u32, u32) {
    let mut macs: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut ignored = 0u32;
    for raw in entries {
        if let Some(hex) = normalize_mac_hex(raw) {
            if seen.insert(hex.clone()) {
                macs.push(hex);
            }
        } else if !raw.trim().is_empty() {
            ignored += 1;
        }
    }
    if macs.is_empty() {
        return (None, 0, ignored);
    }
    let count = macs.len() as u32;
    let Some(expr) = whitelist_bpf_expression(&macs) else {
        return (None, count, ignored);
    };
    let arg = format!("--bpfc={}", expr);
    let compiled = match external_audit::run_capture(
        "hcxdumptool",
        &[&arg],
        Duration::from_secs(5),
    ) {
        Ok((success, stdout, _stderr)) if success && !stdout.trim().is_empty() => stdout,
        Ok((_, _, stderr)) => {
            warn!(
                "Could not compile pwnagotchi whitelist BPF filter: {}",
                stderr.trim()
            );
            return (None, count, ignored);
        }
        Err(e) => {
            warn!("Could not compile pwnagotchi whitelist BPF filter: {}", e);
            return (None, count, ignored);
        }
    };
    if let Err(e) = std::fs::create_dir_all(dir) {
        warn!("Could not create whitelist dir {:?}: {}", dir, e);
        return (None, count, ignored);
    }
    let path = dir.join(format!("pwnagotchi_whitelist_{}.bpf", std::process::id()));
    match std::fs::write(&path, compiled) {
        Ok(()) => (Some(path), count, ignored),
        Err(e) => {
            warn!("Could not write pwnagotchi whitelist BPF {:?}: {}", path, e);
            (None, count, ignored)
        }
    }
}

/// Convert every capture part to hashes and aggregate into the main `.22000`
/// file. Each part keeps its own sidecar hash file too.
fn convert_parts_and_aggregate(
    part_paths: &[PathBuf],
    current_capture: &Path,
    hash_path: &Path,
) -> Vec<WpaHashLine> {
    let mut candidates: Vec<PathBuf> = part_paths.to_vec();
    if !candidates.iter().any(|p| p == current_capture) {
        candidates.push(current_capture.to_path_buf());
    }
    let mut all: Vec<WpaHashLine> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for part in candidates {
        if !part.is_file() {
            continue;
        }
        let size = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if size == 0 {
            continue;
        }
        let part_str = part.to_string_lossy().to_string();
        let part_hash_path = PathBuf::from(crack::hash_file_for_capture(&part_str));
        match external_audit::convert_capture_to_hashes(&part, &part_hash_path, None, None) {
            Ok(hashes) => {
                for hash in hashes {
                    if seen.insert(hash.raw.clone()) {
                        all.push(hash);
                    }
                }
            }
            Err(e) => debug!(
                "pwnagotchi: hash conversion failed for {}: {}",
                part.display(),
                e
            ),
        }
    }
    if !all.is_empty() {
        let content = all
            .iter()
            .map(|h| h.raw.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        if let Err(e) = std::fs::write(hash_path, content) {
            warn!("pwnagotchi: could not write {:?}: {}", hash_path, e);
        }
    }
    all
}

/// Compute the pwnagotchi mood/face from recent capture activity.
pub fn pwnagotchi_mood(
    elapsed: Duration,
    last_new_hash: Option<Instant>,
) -> (&'static str, &'static str) {
    if let Some(t) = last_new_hash {
        let since = t.elapsed().as_secs();
        if since <= 10 {
            return ("intense", PWN_FACE_INTENSE);
        }
        if since <= 60 {
            return ("happy", PWN_FACE_HAPPY);
        }
    }
    if elapsed.as_secs() < 15 {
        ("awake", PWN_FACE_AWAKE)
    } else {
        ("bored", PWN_FACE_BORED)
    }
}

struct Tracker<'a> {
    cfg: &'a PwnagotchiConfig,
    started: Instant,
    recon_time: u32,
    whitelist_count: u32,
    part_paths: Vec<PathBuf>,
    current_capture: PathBuf,
    hashes: Vec<WpaHashLine>,
    last_new_hash: Option<Instant>,
    last_event: Option<String>,
}

impl<'a> Tracker<'a> {
    fn epoch(&self) -> u32 {
        (self.started.elapsed().as_secs() / self.recon_time.max(1) as u64) as u32 + 1
    }

    fn captured_bytes(&self, parts: u32) -> u64 {
        let mut paths = self.part_paths.clone();
        if parts == 0 || !paths.iter().any(|p| p == &self.current_capture) {
            paths.push(self.current_capture.clone());
        }
        paths
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum()
    }

    fn status(&self, running: bool, phase: &str, message: String, parts: u32) -> PwnagotchiStatus {
        let elapsed = self.started.elapsed();
        let (mood, face) = pwnagotchi_mood(elapsed, self.last_new_hash);
        let handshakes = self
            .hashes
            .iter()
            .filter(|h| h.kind == "handshake")
            .count() as u32;
        let pmkids = self
            .hashes
            .iter()
            .filter(|h| h.kind == "pmkid")
            .count() as u32;
        let bssids: HashSet<&str> = self
            .hashes
            .iter()
            .filter_map(|h| h.bssid_hex.as_deref())
            .collect();
        let last_hash = self.hashes.last();
        PwnagotchiStatus {
            running,
            phase: phase.to_string(),
            message,
            epoch: self.epoch(),
            elapsed_secs: elapsed.as_secs(),
            mode: if self.cfg.active {
                "active".into()
            } else {
                "passive".into()
            },
            mood: mood.to_string(),
            face: face.to_string(),
            hashes_count: self.hashes.len() as u32,
            handshakes_count: handshakes,
            pmkids_count: pmkids,
            bssids_count: bssids.len() as u32,
            captured_bytes: self.captured_bytes(parts),
            whitelist_count: self.whitelist_count,
            parts,
            capture_path: Some(self.cfg.capture_path.clone()),
            hash_path: Some(self.cfg.hash_path.clone()),
            last_pmkid: last_hash.and_then(|h| h.pmkid.clone()),
            last_bssid: last_hash.and_then(|h| h.bssid.clone()),
            last_essid: last_hash.and_then(|h| {
                if h.essid.is_empty() {
                    None
                } else {
                    Some(h.essid.clone())
                }
            }),
            last_event: self.last_event.clone(),
        }
    }
}

fn part_path_for(capture_path: &Path, index: u32) -> PathBuf {
    if index <= 1 {
        return capture_path.to_path_buf();
    }
    let stem = capture_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("pwnagotchi");
    let ext = capture_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("pcapng");
    let parent = capture_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("{}_part{}.{}", stem, index, ext))
}

/// Run a continuous Pwnagotchi-style collection session until stopped.
pub fn run_pwnagotchi<F>(
    cfg: &PwnagotchiConfig,
    stop_flag: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<PwnagotchiOutcome, AetherError>
where
    F: FnMut(PwnagotchiStatus),
{
    let hcx = external_audit::hcxdumptool_info();
    if !external_audit::hcxdumptool_compatible(&hcx) {
        return Err(AetherError::CommandFailed {
            command: "hcxdumptool".into(),
            detail: if !hcx.installed {
                "Pwnagotchi mode requires hcxdumptool 7.x+ (sudo apt install hcxtools).".into()
            } else {
                format!(
                    "Pwnagotchi mode requires hcxdumptool 7.x+ (found {}).",
                    hcx.version.unwrap_or_else(|| "unknown".into())
                )
            },
        });
    }
    if !external_audit::command_exists("hcxpcapngtool") {
        return Err(AetherError::CommandFailed {
            command: "hcxpcapngtool".into(),
            detail: "Pwnagotchi mode requires hcxpcapngtool (sudo apt install hcxtools).".into(),
        });
    }

    let capture_path = PathBuf::from(&cfg.capture_path);
    let hash_path = PathBuf::from(&cfg.hash_path);
    if let Some(parent) = capture_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok();
        }
    }
    if let Some(parent) = hash_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok();
        }
    }

    let recon_time = cfg
        .recon_time_secs
        .unwrap_or(PWN_RECON_TIME_SECS)
        .clamp(5, 600);
    let dwell = cfg
        .channel_dwell_secs
        .unwrap_or(PWN_MIN_RECON_TIME_SECS)
        .clamp(2, 60);
    let probe_interval = Duration::from_millis(cfg.probe_interval_ms.unwrap_or(3000).clamp(500, 30000));
    let whitelist_dir = capture_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let (whitelist_bpf, whitelist_count, ignored_whitelist) =
        compile_whitelist_bpf(&cfg.whitelist_bssids, &whitelist_dir);
    if whitelist_count > 0 && whitelist_bpf.is_none() {
        return Err(AetherError::CommandFailed {
            command: "hcxdumptool --bpfc".into(),
            detail: "Could not compile the whitelist protection BPF filter — check hcxdumptool/libpcap and try again.".into(),
        });
    }

    let started = Instant::now();
    let mut part_index: u32 = 1;
    let mut current_capture = part_path_for(&capture_path, part_index);
    let mut tracker = Tracker {
        cfg,
        started,
        recon_time,
        whitelist_count,
        part_paths: vec![current_capture.clone()],
        current_capture: current_capture.clone(),
        hashes: Vec::new(),
        last_new_hash: None,
        last_event: if ignored_whitelist > 0 {
            Some(format!(
                "Ignored {} whitelist entr{} that are not BSSID MACs",
                ignored_whitelist,
                if ignored_whitelist == 1 { "y" } else { "ies" }
            ))
        } else {
            None
        },
    };

    let mode_label = if cfg.active {
        "active (assoc/PMKID + deauth + passive sniff)"
    } else {
        "passive sniff only"
    };
    let initial_message = format!(
        "Pwnagotchi mode armed on {} — {} · hopping {} · epoch {}s",
        cfg.interface,
        mode_label,
        if cfg.channels.is_empty() {
            "all supported channels".to_string()
        } else {
            format!("channels {:?}", cfg.channels)
        },
        recon_time
    );
    on_progress(tracker.status(true, "setup", initial_message.clone(), part_index));

    let mut stopped = false;
    let mut error: Option<String> = None;
    let mut last_hash_count = 0usize;
    let mut rapid_exits = 0u32;
    let mut last_probe = Instant::now() - probe_interval;
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    'outer: loop {
        if stop_flag.load(Ordering::Relaxed) {
            stopped = true;
            break;
        }
        current_capture = part_path_for(&capture_path, part_index);
        tracker.current_capture = current_capture.clone();
        if !tracker.part_paths.iter().any(|p| p == &current_capture) {
            tracker.part_paths.push(current_capture.clone());
        }
        let _ = std::fs::remove_file(&current_capture);

        let spec = PwnagotchiSpec {
            interface: cfg.interface.clone(),
            output_capture: current_capture.to_string_lossy().to_string(),
            active: cfg.active,
            channels: cfg.channels.clone(),
            channel_dwell_secs: dwell,
            bpf_file: whitelist_bpf.clone(),
        };
        let args = build_pwnagotchi_args(&spec);
        info!("Launching pwnagotchi mode: hcxdumptool {}", args.join(" "));
        let mut cmd = Command::new("hcxdumptool");
        cmd.args(&args);
        let mut child = match ManagedChild::spawn(&mut cmd, "hcxdumptool") {
            Ok(child) => child,
            Err(e) => {
                error = Some(e.to_string());
                break;
            }
        };
        tracker.last_event = Some(format!(
            "Part {} started — hcxdumptool active, collecting handshakes/PMKIDs",
            part_index
        ));
        on_progress(tracker.status(
            true,
            "running",
            format!(
                "{} — part {} · {}s epoch · {} hash(es) collected",
                initial_message, part_index, recon_time, tracker.hashes.len()
            ),
            part_index,
        ));

        let part_started = Instant::now();
        let mut exit_status = None;

        loop {
            if stop_flag.load(Ordering::Relaxed) {
                stopped = true;
                child.terminate(Duration::from_secs(1));
                break 'outer;
            }
            if exit_status.is_none() {
                match child.try_wait() {
                    Ok(Some(status)) => exit_status = Some(status),
                    Ok(None) => {}
                    Err(_) => {}
                }
            }

            if last_probe.elapsed() >= probe_interval {
                last_probe = Instant::now();
                let hashes = convert_parts_and_aggregate(
                    &tracker.part_paths,
                    &current_capture,
                    &hash_path,
                );
                if hashes.len() > last_hash_count {
                    let added = hashes.len() - last_hash_count;
                    tracker.last_new_hash = Some(Instant::now());
                    last_hash_count = hashes.len();
                    tracker.last_event = Some(format!(
                        "{} new crackable hash{} captured ({} total)",
                        added,
                        if added == 1 { "" } else { "es" },
                        hashes.len()
                    ));
                }
                tracker.hashes = hashes;
            }

            if last_emit.elapsed() >= Duration::from_millis(900) {
                let msg = format!(
                    "Pwnagotchi {} on {} · epoch {} · {} hash(es) ({} handshake, {} PMKID) · part {}",
                    tracker.status(true, "", String::new(), part_index).mode,
                    cfg.interface,
                    tracker.epoch(),
                    tracker.hashes.len(),
                    tracker
                        .hashes
                        .iter()
                        .filter(|h| h.kind == "handshake")
                        .count(),
                    tracker
                        .hashes
                        .iter()
                        .filter(|h| h.kind == "pmkid")
                        .count(),
                    part_index
                );
                on_progress(tracker.status(true, "running", msg, part_index));
                last_emit = Instant::now();
            }

            if exit_status.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(120));
        }

        child.join_readers();
        let tail = child.tail(400);
        let part_elapsed = part_started.elapsed();
        // Final harvest for this part.
        let hashes =
            convert_parts_and_aggregate(&tracker.part_paths, &current_capture, &hash_path);
        if hashes.len() > last_hash_count {
            tracker.last_new_hash = Some(Instant::now());
            last_hash_count = hashes.len();
        }
        tracker.hashes = hashes;

        if stopped || stop_flag.load(Ordering::Relaxed) {
            stopped = true;
            break;
        }

        // Restart promptly when hcxdumptool exits (e.g. watchdog after a long
        // quiet period). Bail with a diagnostic if it exits immediately
        // repeatedly (broken driver/interface).
        if part_elapsed < Duration::from_secs(2) {
            rapid_exits += 1;
            if rapid_exits >= 3 {
                error = Some(format!(
                    "hcxdumptool exited immediately ({}): {}",
                    exit_status
                        .and_then(|s| s.code())
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "signal".into()),
                    if tail.is_empty() { "no output" } else { &tail }
                ));
                break;
            }
        } else {
            rapid_exits = 0;
        }

        tracker.last_event = Some(format!(
            "hcxdumptool exited — restarting collection as part {}",
            part_index + 1
        ));
        on_progress(tracker.status(
            true,
            "restarting",
            format!(
                "hcxdumptool exited — restarting Pwnagotchi collection (part {})…",
                part_index + 1
            ),
            part_index,
        ));
        part_index = part_index.saturating_add(1);
        sleep_until_or_stop(Duration::from_secs(1), &stop_flag);
        if stop_flag.load(Ordering::Relaxed) {
            stopped = true;
            break;
        }
    }

    // Final conversion pass after hcxdumptool has released the capture files.
    let hashes = convert_parts_and_aggregate(&tracker.part_paths, &current_capture, &hash_path);
    tracker.hashes = hashes;
    if let Some(file) = &whitelist_bpf {
        let _ = std::fs::remove_file(file);
    }

    let outcome = PwnagotchiOutcome {
        stopped,
        error,
        capture_path: Some(cfg.capture_path.clone()),
        hash_path: if tracker.hashes.is_empty() {
            None
        } else {
            Some(cfg.hash_path.clone())
        },
        hashes: tracker.hashes.clone(),
        elapsed: started.elapsed(),
        parts: tracker
            .part_paths
            .iter()
            .filter(|p| p.is_file())
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
    };
    Ok(outcome)
}

/// Validate/extract a pcapng with hcxpcapngtool into readable hash lines (used
/// by tests / summaries).
#[allow(dead_code)]
pub fn summarize_hashes(hashes: &[WpaHashLine]) -> String {
    let bssids: HashSet<String> = hashes
        .iter()
        .filter_map(|h| h.bssid.clone())
        .collect();
    let essids: HashSet<String> = hashes
        .iter()
        .filter_map(|h| {
            let decoded = hex_decode_string(&h.essid_hex)
                .map(|b| String::from_utf8_lossy(&b).to_string())
                .unwrap_or_default();
            (!decoded.is_empty()).then_some(decoded)
        })
        .collect();
    format!(
        "{} hash(es) across {} BSSID(s): {}",
        hashes.len(),
        bssids.len(),
        essids.into_iter().collect::<Vec<_>>().join(", ")
    )
}

/// Parse a hash file produced by pwnagotchi mode (helper for tests).
#[allow(dead_code)]
pub fn parse_hash_file(content: &str) -> Vec<WpaHashLine> {
    content.lines().filter_map(parse_wpa_hash_line).collect()
}

// ─────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_active_pwnagotchi_args_like_playbook() {
        let spec = PwnagotchiSpec {
            interface: "wlan0mon".into(),
            output_capture: "/tmp/pwn.pcapng".into(),
            active: true,
            channels: vec![],
            channel_dwell_secs: 5,
            bpf_file: Some(PathBuf::from("/tmp/wl.bpf")),
        };
        let args = build_pwnagotchi_args(&spec);
        assert_eq!(args[0], "-w");
        assert_eq!(args[1], "/tmp/pwn.pcapng");
        assert!(args.windows(2).any(|w| w == ["-i", "wlan0mon"]));
        assert!(args.iter().any(|a| a == "-F"));
        assert!(!args.iter().any(|a| a == "-c"));
        assert!(args.windows(2).any(|w| w == ["-t", "5"]));
        assert!(args.iter().any(|a| a == "--bpf=/tmp/wl.bpf"));
        // Active mode must NOT disable PMKID association or deauth/disassociation.
        assert!(!args.iter().any(|a| a == "--associationmax=0"));
        assert!(!args.iter().any(|a| a == "--disable_disassociation"));
        assert!(!args.iter().any(|a| a == "--proberesponsetx=0"));
        // Continuous collection must not exit on first EAPOL or timeout.
        assert!(!args.iter().any(|a| a.starts_with("--exitoneapol")));
        assert!(!args.iter().any(|a| a.starts_with("--tot")));
    }

    #[test]
    fn builds_passive_pwnagotchi_args_without_transmissions() {
        let spec = PwnagotchiSpec {
            interface: "wlan0".into(),
            output_capture: "/tmp/pwn.pcapng".into(),
            active: false,
            channels: vec![1, 6, 11],
            channel_dwell_secs: 10,
            bpf_file: None,
        };
        let args = build_pwnagotchi_args(&spec);
        assert!(args.windows(2).any(|w| w == ["-c", "1a,6a,11a"]));
        assert!(args.windows(2).any(|w| w == ["-t", "10"]));
        for flag in external_audit::HCXDUMPTOOL_PASSIVE_OPTIONS {
            assert!(args.iter().any(|a| a == flag));
        }
        assert!(!args.iter().any(|a| a == "-F"));
        assert!(!args.iter().any(|a| a.starts_with("--bpf")));
        assert!(!args.iter().any(|a| a.starts_with("--filterlist_ap")));
        assert!(!args.iter().any(|a| a == "--silent"));
    }

    #[test]
    fn whitelist_bpf_expression_protects_each_mac() {
        let expr = whitelist_bpf_expression(&[
            "aa:bb:cc:dd:ee:ff".into(),
            "112233445566".into(),
        ])
        .expect("expression");
        assert_eq!(
            expr,
            "not wlan addr1 AA:BB:CC:DD:EE:FF and not wlan addr2 AA:BB:CC:DD:EE:FF and not wlan addr3 AA:BB:CC:DD:EE:FF and not wlan addr1 11:22:33:44:55:66 and not wlan addr2 11:22:33:44:55:66 and not wlan addr3 11:22:33:44:55:66"
        );
        assert!(whitelist_bpf_expression(&[]).is_none());
        assert!(whitelist_bpf_expression(&["not-a-mac".into()]).is_none());
    }

    #[test]
    fn whitelist_compile_ignores_non_mac_entries() {
        let dir = std::env::temp_dir().join(format!("aether-wl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (path, count, ignored) = compile_whitelist_bpf(&["OnlyESSID".into()], &dir);
        assert!(path.is_none());
        assert_eq!(count, 0);
        assert_eq!(ignored, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dwell_time_is_clamped_for_hcxdumptool() {
        let spec = PwnagotchiSpec {
            interface: "wlan0".into(),
            output_capture: "/tmp/pwn.pcapng".into(),
            active: true,
            channels: vec![],
            channel_dwell_secs: 1,
            bpf_file: None,
        };
        let args = build_pwnagotchi_args(&spec);
        assert!(args.windows(2).any(|w| w == ["-t", "2"]));
    }

    #[test]
    fn part_paths_follow_capture_stem() {
        let main = PathBuf::from("/tmp/captures/pwnagotchi_123.pcapng");
        assert_eq!(part_path_for(&main, 1), main);
        assert_eq!(
            part_path_for(&main, 2),
            PathBuf::from("/tmp/captures/pwnagotchi_123_part2.pcapng")
        );
    }

    #[test]
    fn mood_follows_activity() {
        let (mood, face) = pwnagotchi_mood(Duration::from_secs(60), None);
        assert_eq!(mood, "bored");
        assert_eq!(face, PWN_FACE_BORED);

        let (mood, face) = pwnagotchi_mood(Duration::from_secs(60), Some(Instant::now()));
        assert_eq!(mood, "intense");
        assert_eq!(face, PWN_FACE_INTENSE);

        let recent = Instant::now() - Duration::from_secs(30);
        let (mood, _) = pwnagotchi_mood(Duration::from_secs(60), Some(recent));
        assert_eq!(mood, "happy");
    }

    #[test]
    fn parses_hash_file_lines() {
        let line = "WPA*02*0240227a5d4a4f6d3b2c1a0f9e8d7c6b*aa:bb:cc:dd:ee:ff*021122334455*4d794e6574*0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20*0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20*00";
        let parsed = parse_hash_file(line);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].kind, "handshake");
        assert!(summarize_hashes(&parsed).contains("1 hash(es)"));
    }
}
