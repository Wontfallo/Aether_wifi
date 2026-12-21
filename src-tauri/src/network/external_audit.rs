//! External WiFi audit engines: `hcxdumptool` / `hcxpcapngtool` (primary,
//! proven external path used by wifite) and an optional `bettercap` engine.
//!
//! hcxdumptool 7+ owns the monitor-mode lifecycle of its capture interface. It
//! refuses to run on an interface another tool left in monitor mode, so we
//! hand the interface over to managed mode before launch and restore the
//! previous mode (monitor) afterwards. Completed handshakes/PMKIDs are
//! validated by converting the resulting capture with `hcxpcapngtool -o` and
//! filtering `WPA*` mode-22000 lines in Rust by target BSSID / ESSID.

use crate::error::AetherError;
use log::{debug, info, warn};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Passive hcxdumptool 7.x flags: disable every kind of transmission so the
/// capture is a true passive dumper (no AP association/PMKID attempts, no
/// probe responses, no disassociation/deauth frames, no M2 client attacks).
pub const HCXDUMPTOOL_PASSIVE_OPTIONS: [&str; 4] = [
    "--associationmax=0",
    "--proberesponsetx=0",
    "--disable_disassociation",
    "--m2max=0",
];

/// hcxdumptool `--exitoneapol` bitmask: PMKID (1) | M1M2M3 (2) | M1M2 (4).
pub const EXIT_ON_EAPOL_ALL: u32 = 7;

// ─────────────────────────────────────────────────
// Engine selection
// ─────────────────────────────────────────────────

/// Engine requested by the frontend/user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditEngine {
    Auto,
    Native,
    Hcxdumptool,
    Bettercap,
}

impl AuditEngine {
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("auto") => Ok(AuditEngine::Auto),
            Some("native") => Ok(AuditEngine::Native),
            Some("hcxdumptool") | Some("hcx") => Ok(AuditEngine::Hcxdumptool),
            Some("bettercap") => Ok(AuditEngine::Bettercap),
            Some(other) => Err(format!(
                "Unknown audit engine '{}'. Expected auto, native, hcxdumptool or bettercap.",
                other
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            AuditEngine::Auto => "auto",
            AuditEngine::Native => "native",
            AuditEngine::Hcxdumptool => "hcxdumptool",
            AuditEngine::Bettercap => "bettercap",
        }
    }
}

/// Concrete engine that will execute a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedEngine {
    Native,
    Hcxdumptool,
    Bettercap,
}

impl ResolvedEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            ResolvedEngine::Native => "native",
            ResolvedEngine::Hcxdumptool => "hcxdumptool",
            ResolvedEngine::Bettercap => "bettercap",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ResolvedEngine::Native => "Native Rust engine",
            ResolvedEngine::Hcxdumptool => "hcxdumptool",
            ResolvedEngine::Bettercap => "bettercap",
        }
    }

    pub fn is_external(&self) -> bool {
        !matches!(self, ResolvedEngine::Native)
    }

    /// Output capture extension used by this engine.
    pub fn capture_extension(&self) -> &'static str {
        match self {
            ResolvedEngine::Hcxdumptool => "pcapng",
            _ => "pcap",
        }
    }
}

// ─────────────────────────────────────────────────
// Tool discovery / version checks
// ─────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolVersion {
    pub installed: bool,
    pub version: Option<String>,
    pub major: Option<u32>,
}

/// Search PATH plus standard sbin locations for an executable.
pub fn command_exists(program: &str) -> bool {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(':') {
            if !dir.is_empty() && Path::new(dir).join(program).is_file() {
                return true;
            }
        }
    }
    for dir in [
        "/usr/sbin",
        "/sbin",
        "/usr/bin",
        "/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
    ] {
        if Path::new(dir).join(program).is_file() {
            return true;
        }
    }
    false
}

#[derive(Debug)]
struct ToolRun {
    success: bool,
    #[allow(dead_code)]
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_tool(program: &str, args: &[&str], timeout: Duration) -> Result<ToolRun, AetherError> {
    run_tool_with_env(program, args, timeout, &[])
}

fn run_tool_with_env(
    program: &str,
    args: &[&str],
    timeout: Duration,
    extra_env: &[(String, String)],
) -> Result<ToolRun, AetherError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|e| AetherError::CommandFailed {
        command: format!("{} {}", program, args.join(" ")),
        detail: e.to_string(),
    })?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_thread.join();
                    let _ = stderr_thread.join();
                    return Err(AetherError::CommandFailed {
                        command: format!("{} {}", program, args.join(" ")),
                        detail: format!("Command timed out after {}ms", timeout.as_millis()),
                    });
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                return Err(AetherError::CommandFailed {
                    command: format!("{} {}", program, args.join(" ")),
                    detail: e.to_string(),
                });
            }
        }
    };

    let stdout = String::from_utf8_lossy(&stdout_thread.join().unwrap_or_default()).to_string();
    let stderr = String::from_utf8_lossy(&stderr_thread.join().unwrap_or_default()).to_string();
    Ok(ToolRun {
        success: status.success(),
        code: status.code(),
        stdout,
        stderr,
    })
}

/// Run an external command and return `(success, stdout, stderr)` with a timeout.
pub fn run_capture(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(bool, String, String), AetherError> {
    let run = run_tool(program, args, timeout)?;
    Ok((run.success, run.stdout, run.stderr))
}

/// Like [`run_capture`], but with additional environment variables (e.g.
/// `LD_LIBRARY_PATH` so hashcat's CUDA backend can load NVRTC).
pub fn run_capture_with_env(
    program: &str,
    args: &[&str],
    timeout: Duration,
    extra_env: &[(String, String)],
) -> Result<(bool, String, String), AetherError> {
    let run = run_tool_with_env(program, args, timeout, extra_env)?;
    Ok((run.success, run.stdout, run.stderr))
}

/// Extract the first version-like token (`7.1.2`, `v8.1.0`, ...) from tool output.
pub fn extract_version_token(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        for raw in line.split_whitespace() {
            let token = raw.trim_matches(|c: char| {
                !(c.is_ascii_alphanumeric() || c == '.' || c == 'v' || c == 'V')
            });
            let stripped = token.trim_start_matches(['v', 'V']);
            if stripped.is_empty() || !stripped.contains('.') {
                continue;
            }
            if stripped.chars().next().is_some_and(|c| c.is_ascii_digit())
                && stripped.chars().all(|c| c.is_ascii_digit() || c == '.')
            {
                return Some(token.to_string());
            }
        }
    }
    None
}

pub fn parse_major_version(version: &str) -> Option<u32> {
    version
        .trim()
        .trim_start_matches(['v', 'V'])
        .split('.')
        .next()
        .and_then(|s| s.parse::<u32>().ok())
}

/// Run `<program> --version` and return parsed version details.
pub fn probe_tool_version(program: &str) -> ToolVersion {
    if !command_exists(program) {
        return ToolVersion::default();
    }
    let run = run_tool(program, &["--version"], Duration::from_secs(3))
        .or_else(|_| run_tool(program, &["-version"], Duration::from_secs(3)));
    let version = run
        .ok()
        .and_then(|r| extract_version_token(&format!("{}\n{}", r.stdout, r.stderr)));
    let major = version.as_deref().and_then(parse_major_version);
    ToolVersion {
        installed: true,
        version,
        major,
    }
}

/// hcxdumptool must be 7.x+ for the `-w`/`-c <ch><band>`/`--bpf`/`--exitoneapol`
/// command line used here.
pub fn hcxdumptool_info() -> ToolVersion {
    probe_tool_version("hcxdumptool")
}

pub fn hcxdumptool_compatible(info: &ToolVersion) -> bool {
    info.installed && info.major.map(|m| m >= 7).unwrap_or(false)
}

/// Resolve the concrete engine for a request, checking tool availability.
pub fn resolve_engine(requested: AuditEngine) -> Result<ResolvedEngine, String> {
    match requested {
        AuditEngine::Native => Ok(ResolvedEngine::Native),
        AuditEngine::Auto => {
            let hcx = hcxdumptool_info();
            if hcxdumptool_compatible(&hcx) && command_exists("hcxpcapngtool") {
                Ok(ResolvedEngine::Hcxdumptool)
            } else {
                Ok(ResolvedEngine::Native)
            }
        }
        AuditEngine::Hcxdumptool => {
            let hcx = hcxdumptool_info();
            if !hcxdumptool_compatible(&hcx) {
                if !hcx.installed {
                    return Err("hcxdumptool is not installed. Install hcxtools (sudo apt install hcxtools) or choose the native engine.".into());
                }
                return Err(format!(
                    "hcxdumptool {} is too old; Aether requires hcxdumptool 7.x+ (hcxtools).",
                    hcx.version.unwrap_or_else(|| "unknown".into())
                ));
            }
            if !command_exists("hcxpcapngtool") {
                return Err("hcxpcapngtool is not installed. Install hcxtools (sudo apt install hcxtools) or choose the native engine.".into());
            }
            Ok(ResolvedEngine::Hcxdumptool)
        }
        AuditEngine::Bettercap => {
            if command_exists("bettercap") {
                Ok(ResolvedEngine::Bettercap)
            } else {
                Err("bettercap is not installed on PATH. Install bettercap or use the auto/hcxdumptool/native engine.".into())
            }
        }
    }
}

// ─────────────────────────────────────────────────
// Channel / BPF helpers
// ─────────────────────────────────────────────────

/// Build the hcxdumptool channel argument with band suffix (`1a`, `36b`, `5c`).
///
/// `frequency_mhz` (from the target beacon, when known) disambiguates 6 GHz
/// channels that reuse 2.4 GHz channel numbers.
pub fn channel_spec(channel: u16, frequency_mhz: Option<u16>) -> String {
    let suffix = match frequency_mhz {
        Some(f) if (5925..=7125).contains(&f) => 'c',
        Some(f) if (4900..=5925).contains(&f) => 'b',
        Some(f) if (2400..=2500).contains(&f) => 'a',
        _ => {
            if channel <= 14 {
                'a'
            } else if channel <= 177 {
                'b'
            } else {
                'c'
            }
        }
    };
    format!("{}{}", channel, suffix)
}

/// Normalize a MAC address to 12 lowercase hex characters.
pub fn normalize_mac_hex(input: &str) -> Option<String> {
    let clean: String = input
        .trim()
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if clean.len() == 12 {
        Some(clean)
    } else {
        None
    }
}

/// Format 12 hex characters as `AA:BB:CC:DD:EE:FF`.
pub fn format_mac_from_hex(hex: &str) -> Option<String> {
    let clean = normalize_mac_hex(hex)?;
    Some(
        (0..6)
            .map(|i| clean[i * 2..i * 2 + 2].to_ascii_uppercase())
            .collect::<Vec<_>>()
            .join(":"),
    )
}

pub fn hex_encode_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn hex_decode_string(hex: &str) -> Option<Vec<u8>> {
    let clean = hex.trim();
    if clean.is_empty() || clean.len() % 2 != 0 {
        return clean.is_empty().then(Vec::new);
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for i in (0..clean.len()).step_by(2) {
        let byte = u8::from_str_radix(&clean[i..i + 2], 16).ok()?;
        out.push(byte);
    }
    Some(out)
}

/// Compile a `wlan addr3 <bssid>` BPF filter via hcxdumptool into a reusable
/// filter file. Returns `None` if compilation fails.
pub fn compile_target_bpf(bssid_hex: &str) -> Option<PathBuf> {
    let clean = normalize_mac_hex(bssid_hex)?;
    let arg = format!("--bpfc=wlan addr3 {}", clean);
    let run = run_tool("hcxdumptool", &[&arg], Duration::from_secs(5)).ok()?;
    if !run.success || run.stdout.trim().is_empty() {
        warn!(
            "Failed to compile hcxdumptool BPF filter for {}: {}",
            clean,
            strip_ansi(&run.stderr).trim()
        );
        return None;
    }
    let dir = std::env::temp_dir().join("aether-audit");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        warn!("Could not create BPF dir {:?}: {}", dir, e);
        return None;
    }
    let path = dir.join(format!("target_{}.bpf", clean));
    match std::fs::write(&path, run.stdout) {
        Ok(()) => Some(path),
        Err(e) => {
            warn!("Could not write BPF filter {:?}: {}", path, e);
            None
        }
    }
}

// ─────────────────────────────────────────────────
// hcxdumptool command builder
// ─────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct HcxdumptoolSpec {
    pub interface: String,
    pub output_capture: String,
    pub channel: Option<u16>,
    pub frequency_mhz: Option<u16>,
    pub target_bssid_hex: Option<String>,
    pub bpf_file: Option<PathBuf>,
    pub passive: bool,
    pub exit_on_eapol: bool,
}

pub fn build_hcxdumptool_args(spec: &HcxdumptoolSpec) -> Vec<String> {
    let mut args = vec![
        "-w".to_string(),
        spec.output_capture.clone(),
        "--rds=0".to_string(),
        "-i".to_string(),
        spec.interface.clone(),
    ];

    if let Some(ch) = spec.channel.filter(|&c| c > 0) {
        args.push("-c".to_string());
        args.push(channel_spec(ch, spec.frequency_mhz));
    } else {
        // Unknown target channel: sweep every frequency the adapter supports
        // instead of hcxdumptool's 2.4 GHz-only default (1a,6a,11a).
        args.push("-F".to_string());
    }

    if let Some(bpf) = &spec.bpf_file {
        args.push(format!("--bpf={}", bpf.display()));
    }

    // Only use --exitoneapol when the BPF filter restricts the capture to the
    // target (or when capturing any AP in passive mode without a target).
    let can_exit_on_target = spec.bpf_file.is_some() || spec.target_bssid_hex.is_none();
    if spec.exit_on_eapol && can_exit_on_target {
        args.push(format!("--exitoneapol={}", EXIT_ON_EAPOL_ALL));
    }

    if spec.passive {
        args.extend(HCXDUMPTOOL_PASSIVE_OPTIONS.iter().map(|s| s.to_string()));
    }

    args
}

// ─────────────────────────────────────────────────
// bettercap command helpers (optional engine)
// ─────────────────────────────────────────────────

pub fn build_bettercap_args(interface: &str) -> Vec<String> {
    vec![
        "--iface".to_string(),
        interface.to_string(),
        "--no-colors".to_string(),
        "--silent".to_string(),
    ]
}

/// Commands sent to bettercap's interactive stdin after startup.
pub fn build_bettercap_bootstrap(
    capture_path: &str,
    target_bssid: Option<&str>,
    passive: bool,
) -> Vec<String> {
    let mut cmds = vec![
        format!("set wifi.handshakes.file {}", capture_path),
        "set wifi.handshakes.aggregate true".to_string(),
        "set wifi.deauth.open false".to_string(),
        "set wifi.deauth.silent true".to_string(),
        "wifi.recon on".to_string(),
    ];
    if !passive {
        if let Some(bssid) = target_bssid {
            cmds.push(format!("wifi.deauth {}", bssid));
        }
    }
    cmds
}

// ─────────────────────────────────────────────────
// Hashcat mode 22000 hash-line parsing / filtering
// ─────────────────────────────────────────────────

/// Parsed `WPA*...` hashcat mode-22000 line.
///
/// Format: `WPA*TYPE*PMKID_OR_MIC*MAC_AP*MAC_STA*ESSID_HEX*...`
/// (indices 0..=5; message-pair field at index 8 for EAPOL hashes).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WpaHashLine {
    pub raw: String,
    pub hash_type: String,
    /// `"handshake"` (type 02) or `"pmkid"` (types 01/03/04).
    pub kind: String,
    /// PMKID or MIC hex value.
    pub value: String,
    pub bssid: Option<String>,
    pub bssid_hex: Option<String>,
    pub station: Option<String>,
    pub station_hex: Option<String>,
    pub essid_hex: String,
    pub essid: String,
    pub pmkid: Option<String>,
    pub mic: Option<String>,
    pub message_pair: Option<u8>,
    pub messages_seen: Vec<u8>,
    pub complete: bool,
}

fn message_pair_messages(pair: u8) -> (Vec<u8>, bool) {
    match pair & 0x07 {
        0 => (vec![1, 2], true), // M1+M2 (EAPOL from M2)
        1 => (vec![1, 4], true), // M1+M4 usable if NONCE_CLIENT is present
        2 => (vec![2, 3], true), // M2+M3 (EAPOL from M2)
        3 => (vec![2, 3], true), // M2+M3 (EAPOL from M3, --all)
        4 => (vec![3, 4], false),
        5 => (vec![3, 4], false),
        _ => (Vec::new(), false),
    }
}

pub fn parse_wpa_hash_line(line: &str) -> Option<WpaHashLine> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    // hcxpcapngtool --add-timestamp appends whitespace-columns; the hash is
    // always the first token.
    let token = trimmed.split_whitespace().next()?;
    let fields: Vec<&str> = token.split('*').collect();
    if fields.len() < 6 || fields[0] != "WPA" {
        return None;
    }
    let hash_type = fields[1].to_ascii_uppercase();
    if !matches!(hash_type.as_str(), "01" | "02" | "03" | "04") {
        return None;
    }
    let kind = if hash_type == "02" {
        "handshake"
    } else {
        "pmkid"
    };
    let value = fields[2].to_ascii_lowercase();
    let bssid_hex = normalize_mac_hex(fields[3]);
    let station_hex = normalize_mac_hex(fields[4]);
    let bssid = bssid_hex.as_deref().and_then(format_mac_from_hex);
    let station = station_hex.as_deref().and_then(format_mac_from_hex);
    let essid_hex = fields[5].trim().to_ascii_lowercase();
    let essid = hex_decode_string(&essid_hex)
        .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
        .unwrap_or_default();
    let message_pair = fields
        .get(8)
        .and_then(|field| u8::from_str_radix(field.trim(), 16).ok());

    let (messages_seen, complete) = if kind == "handshake" {
        match message_pair {
            Some(pair) => message_pair_messages(pair),
            None => (Vec::new(), true),
        }
    } else {
        (Vec::new(), true)
    };

    Some(WpaHashLine {
        raw: token.to_string(),
        hash_type,
        kind: kind.to_string(),
        pmkid: (kind == "pmkid").then(|| value.clone()),
        mic: (kind == "handshake").then(|| value.clone()),
        value,
        bssid,
        bssid_hex,
        station,
        station_hex,
        essid_hex,
        essid,
        message_pair,
        messages_seen,
        complete,
    })
}

/// Return true when a raw `WPA*` line matches the optional BSSID/ESSID filters.
pub fn hash_line_matches(
    line: &str,
    target_bssid_hex: Option<&str>,
    target_essid_hex: Option<&str>,
) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(token) = trimmed.split_whitespace().next() else {
        return false;
    };
    let fields: Vec<&str> = token.split('*').collect();
    if fields.len() < 6 || fields[0] != "WPA" {
        return false;
    }
    if !matches!(
        fields[1].to_ascii_uppercase().as_str(),
        "01" | "02" | "03" | "04"
    ) {
        return false;
    }
    if let Some(target) = target_bssid_hex.and_then(normalize_mac_hex) {
        if normalize_mac_hex(fields[3]).as_deref() != Some(target.as_str()) {
            return false;
        }
    }
    if let Some(target) = target_essid_hex {
        let target = target.trim().to_ascii_lowercase();
        if !target.is_empty() && fields[5].trim().to_ascii_lowercase() != target {
            return false;
        }
    }
    true
}

fn dedupe_hashes(lines: Vec<WpaHashLine>) -> Vec<WpaHashLine> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        if seen.insert(line.raw.clone()) {
            out.push(line);
        }
    }
    out
}

fn rewrite_hash_file(hash_path: &Path, hashes: &[WpaHashLine]) -> Result<(), AetherError> {
    if hashes.is_empty() {
        let _ = std::fs::remove_file(hash_path);
        return Ok(());
    }
    let content = hashes
        .iter()
        .map(|h| h.raw.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(hash_path, content).map_err(|e| {
        AetherError::CaptureError(format!(
            "Failed to write hash file '{}': {}",
            hash_path.display(),
            e
        ))
    })
}

/// Convert any pcap/pcapng/cap capture to a filtered hashcat mode-22000 file
/// using `hcxpcapngtool`, validating and filtering lines in Rust.
pub fn convert_capture_to_hashes(
    capture_path: &Path,
    hash_output_path: &Path,
    target_bssid_hex: Option<&str>,
    target_essid_hex: Option<&str>,
) -> Result<Vec<WpaHashLine>, AetherError> {
    if !command_exists("hcxpcapngtool") {
        return Err(AetherError::CommandFailed {
            command: "hcxpcapngtool".into(),
            detail:
                "hcxpcapngtool not found on PATH. Install hcxtools (sudo apt install hcxtools)."
                    .into(),
        });
    }
    if !capture_path.exists() {
        return Ok(Vec::new());
    }
    if let Some(parent) = hash_output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok();
        }
    }
    // hcxpcapngtool appends to existing output files — always start clean.
    let _ = std::fs::remove_file(hash_output_path);

    let out_arg = hash_output_path.to_string_lossy().to_string();
    let cap_arg = capture_path.to_string_lossy().to_string();
    let run = run_tool(
        "hcxpcapngtool",
        &["-o", &out_arg, &cap_arg],
        Duration::from_secs(30),
    )?;
    if !run.success {
        debug!(
            "hcxpcapngtool exited non-zero for {}: {}",
            capture_path.display(),
            strip_ansi(&run.stderr).trim()
        );
    }

    let raw = std::fs::read_to_string(hash_output_path).unwrap_or_default();
    let mut parsed = Vec::new();
    for line in raw.lines() {
        if let Some(parsed_line) = parse_wpa_hash_line(line) {
            if let Some(target) = target_bssid_hex.and_then(normalize_mac_hex) {
                if parsed_line.bssid_hex.as_deref() != Some(target.as_str()) {
                    continue;
                }
            }
            if let Some(target) = target_essid_hex {
                let target = target.trim().to_ascii_lowercase();
                if !target.is_empty() && parsed_line.essid_hex != target {
                    continue;
                }
            }
            parsed.push(parsed_line);
        }
    }
    let parsed = dedupe_hashes(parsed);
    rewrite_hash_file(hash_output_path, &parsed)?;
    Ok(parsed)
}

pub fn hashes_messages(hashes: &[WpaHashLine]) -> Vec<u8> {
    let mut seen = BTreeSet::new();
    for hash in hashes {
        for m in &hash.messages_seen {
            seen.insert(*m);
        }
    }
    seen.into_iter().collect()
}

pub fn hashes_pmkid(hashes: &[WpaHashLine]) -> Option<String> {
    hashes.iter().find_map(|h| h.pmkid.clone())
}

// ─────────────────────────────────────────────────
// Interface handover helpers
// ─────────────────────────────────────────────────

#[cfg(target_os = "linux")]
pub fn query_interface_mode(interface: &str) -> Option<String> {
    let run = run_tool("iw", &["dev", interface, "info"], Duration::from_secs(2)).ok()?;
    if !run.success {
        return None;
    }
    for line in run.stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("type ") {
            return Some(rest.trim().to_ascii_lowercase());
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
pub fn query_interface_mode(_interface: &str) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn interface_is_up(interface: &str) -> Option<bool> {
    let flags = std::fs::read_to_string(format!("/sys/class/net/{}/flags", interface)).ok()?;
    let value = u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16).ok()?;
    Some((value & 1) != 0)
}

#[cfg(not(target_os = "linux"))]
fn interface_is_up(_interface: &str) -> Option<bool> {
    None
}

#[cfg(target_os = "linux")]
fn set_interface_type(interface: &str, mode: &str, was_up: bool) -> bool {
    let _ = run_tool(
        "ip",
        &["link", "set", interface, "down"],
        Duration::from_secs(3),
    );
    let switched = run_tool(
        "iw",
        &["dev", interface, "set", "type", mode],
        Duration::from_secs(3),
    )
    .map(|r| r.success)
    .unwrap_or(false);
    if !switched {
        warn!(
            "Failed to switch '{}' to {} mode for external audit handover.",
            interface, mode
        );
    }
    if was_up {
        let _ = run_tool(
            "ip",
            &["link", "set", interface, "up"],
            Duration::from_secs(3),
        );
    }
    switched
}

#[cfg(not(target_os = "linux"))]
fn set_interface_type(_interface: &str, _mode: &str, _was_up: bool) -> bool {
    false
}

/// Tracks the interface mode before handing it to an external tool and
/// restores that mode (typically monitor mode + resume capture) on drop.
#[derive(Debug, Clone)]
pub struct InterfaceHandover {
    interface: String,
    previous_mode: Option<String>,
    was_up: bool,
    restored: bool,
}

impl InterfaceHandover {
    pub fn was_monitor(&self) -> bool {
        matches!(self.previous_mode.as_deref(), Some("monitor"))
    }

    pub fn previous_mode(&self) -> Option<&str> {
        self.previous_mode.as_deref()
    }

    /// Restore the original interface mode immediately (idempotent).
    pub fn restore_now(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        match self.previous_mode.as_deref() {
            Some("monitor") => {
                #[cfg(target_os = "linux")]
                {
                    set_interface_type(&self.interface, "monitor", self.was_up);
                }
            }
            Some("managed") => {
                #[cfg(target_os = "linux")]
                {
                    if query_interface_mode(&self.interface).as_deref() != Some("managed") {
                        set_interface_type(&self.interface, "managed", self.was_up);
                    }
                }
            }
            _ => {}
        }
        if self.previous_mode.is_some() {
            info!(
                "Restored {} to {} mode after external audit.",
                self.interface,
                self.previous_mode.as_deref().unwrap_or("unknown")
            );
        }
    }
}

impl Drop for InterfaceHandover {
    fn drop(&mut self) {
        self.restore_now();
    }
}

/// Best-effort switch of an interface to a concrete `iw` type (`monitor` /
/// `managed`). Brings the interface down before changing type and back up if it
/// was up before.
pub fn switch_interface_mode(interface: &str, mode: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        let was_up = interface_is_up(interface).unwrap_or(true);
        set_interface_type(interface, mode, was_up)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (interface, mode);
        false
    }
}

/// Ensure an interface is in monitor mode for airodump-ng / aireplay-ng /
/// reaver / bully / native libpcap capture+injection. Also releases the
/// interface from NetworkManager (best effort).
pub fn ensure_monitor_mode(interface: &str) -> Result<(), AetherError> {
    #[cfg(target_os = "linux")]
    {
        if query_interface_mode(interface).as_deref() == Some("monitor") {
            return Ok(());
        }
        if command_exists("nmcli") {
            let _ = run_tool(
                "nmcli",
                &["device", "set", interface, "managed", "no"],
                Duration::from_secs(2),
            );
        }
        if switch_interface_mode(interface, "monitor") {
            if query_interface_mode(interface).as_deref() == Some("monitor") {
                info!("Interface {} is now in monitor mode.", interface);
                return Ok(());
            }
        }
        Err(AetherError::CaptureError(format!(
            "Could not switch '{}' to monitor mode (root privileges and a monitor/injection-capable adapter are required).",
            interface
        )))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = interface;
        Err(AetherError::UnsupportedPlatform(
            "Monitor mode switching is only supported on Linux.".into(),
        ))
    }
}

/// Read the interface MAC address from sysfs (uppercase `AA:BB:CC:DD:EE:FF`).
pub fn interface_mac(interface: &str) -> Option<String> {
    let raw = std::fs::read_to_string(format!("/sys/class/net/{}/address", interface)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_ascii_uppercase())
    }
}

/// Prepare an interface for hcxdumptool/bettercap: release NetworkManager
/// (best effort) and hand monitor-mode interfaces back to managed mode.
pub fn prepare_interface_for_external(interface: &str) -> InterfaceHandover {
    let previous_mode = query_interface_mode(interface);
    let was_up = interface_is_up(interface).unwrap_or(true);

    #[cfg(target_os = "linux")]
    if command_exists("nmcli") {
        let _ = run_tool(
            "nmcli",
            &["device", "set", interface, "managed", "no"],
            Duration::from_secs(2),
        );
    }

    if previous_mode.as_deref() == Some("monitor") {
        #[cfg(target_os = "linux")]
        {
            let _ = set_interface_type(interface, "managed", was_up);
        }
    }

    info!(
        "External audit handover: {} (previous mode: {}, was_up: {})",
        interface,
        previous_mode.as_deref().unwrap_or("unknown"),
        was_up
    );

    InterfaceHandover {
        interface: interface.to_string(),
        previous_mode,
        was_up,
        restored: false,
    }
}

// ─────────────────────────────────────────────────
// External capture session
// ─────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct ExternalSessionConfig {
    pub engine: ResolvedEngine,
    pub interface: String,
    pub output_capture_path: String,
    pub hash_file_path: String,
    pub channel: Option<u16>,
    pub frequency_mhz: Option<u16>,
    pub target_bssid_hex: Option<String>,
    pub target_bssid_display: Option<String>,
    pub target_essid_hex: Option<String>,
    pub passive: bool,
    pub deauth_interval: Duration,
    pub probe_interval: Duration,
    /// When set, an active external capture is split into retry cycles: after
    /// this duration without a complete target hash the tool is stopped,
    /// harvested, and relaunched (fresh deauth/association round). This is
    /// what turns hcxdumptool's single active burst into a wifite-style
    /// deauth <-> listen retry loop instead of waiting on its watchdog.
    pub cycle_timeout: Option<Duration>,
    /// Optional cap on retry cycles (None = retry until success/stop).
    pub max_attempts: Option<u32>,
    /// Pause between failed capture cycles.
    pub retry_delay: Duration,
    /// Overall wall-clock budget for the session (None = unlimited). When
    /// reached, the running tool is stopped and the outcome reports timeout.
    pub session_timeout: Option<Duration>,
}

impl ExternalSessionConfig {
    pub fn new(
        engine: ResolvedEngine,
        interface: impl Into<String>,
        output_capture_path: impl Into<String>,
        hash_file_path: impl Into<String>,
    ) -> Self {
        Self {
            engine,
            interface: interface.into(),
            output_capture_path: output_capture_path.into(),
            hash_file_path: hash_file_path.into(),
            channel: None,
            frequency_mhz: None,
            target_bssid_hex: None,
            target_bssid_display: None,
            target_essid_hex: None,
            passive: false,
            deauth_interval: Duration::from_millis(2500),
            probe_interval: Duration::from_millis(750),
            cycle_timeout: None,
            max_attempts: None,
            retry_delay: Duration::from_millis(350),
            session_timeout: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExternalProgress {
    pub phase: String,
    pub message: String,
    pub progress: f32,
    pub attempt: u32,
    pub messages_seen: Vec<u8>,
    pub eapol_frames: u32,
    pub clients: Vec<String>,
    pub pmkid: Option<String>,
    pub hash_file: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExternalOutcome {
    pub complete: bool,
    pub pcap_path: Option<String>,
    pub hash_file: Option<String>,
    pub hashes: Vec<WpaHashLine>,
    pub pmkid: Option<String>,
    pub messages_seen: Vec<u8>,
    pub attempts: u32,
    pub stopped: bool,
    /// Human-readable failure reason when the external tool ended without a
    /// crackable hash and was not stopped by the user.
    pub error: Option<String>,
    pub stderr_tail: String,
    pub elapsed: Duration,
}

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

fn summarize_tool_failure(log: &str) -> Option<String> {
    let clean = strip_ansi(log);
    let lower = clean.to_ascii_lowercase();
    if lower.contains("exit on watchdog") {
        return Some(
            "No packets received (watchdog timeout) — check the adapter/interface.".into(),
        );
    }
    if lower.contains("exit on tot") {
        return Some("hcxdumptool capture timer expired.".into());
    }
    if lower.contains("operation not permitted") || lower.contains("permission denied") {
        return Some("Permission denied — run Aether with root/CAP_NET_RAW privileges.".into());
    }
    for line in clean.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let l = trimmed.to_ascii_lowercase();
        if l.starts_with("warning") || l.starts_with("make sure") || l.starts_with("starting") {
            continue;
        }
        if l.contains("error")
            || l.contains("failed")
            || l.contains("busy")
            || l.contains("no such device")
            || l.contains("not supported")
            || l.contains("monitor mode")
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn append_log_tail(log: &Arc<Mutex<String>>, text: &str) {
    if let Ok(mut buf) = log.lock() {
        buf.push_str(text);
        if buf.len() > 32_768 {
            let mut start = buf.len().saturating_sub(24_576);
            while start < buf.len() && !buf.is_char_boundary(start) {
                start += 1;
            }
            buf.drain(..start);
        }
    }
}

fn spawn_reader<R: Read + Send + 'static>(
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
                Ok(_) => append_log_tail(&log, &line),
                Err(_) => break,
            }
        }
    })
}

struct PipedChild {
    child: Child,
    log: Arc<Mutex<String>>,
    stdout_thread: Option<std::thread::JoinHandle<()>>,
    stderr_thread: Option<std::thread::JoinHandle<()>>,
}

impl PipedChild {
    fn spawn(mut cmd: Command, label: &str) -> Result<Self, AetherError> {
        cmd.stdin(if label == "bettercap" {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| {
            AetherError::CaptureError(format!(
                "Failed to start {} (is it installed and on PATH?): {}",
                label, e
            ))
        })?;

        let log = Arc::new(Mutex::new(String::new()));
        let stdout_thread = child
            .stdout
            .take()
            .map(|r| spawn_reader(r, Arc::clone(&log)));
        let stderr_thread = child
            .stderr
            .take()
            .map(|r| spawn_reader(r, Arc::clone(&log)));

        Ok(Self {
            child,
            log,
            stdout_thread,
            stderr_thread,
        })
    }

    fn tail(&self) -> String {
        self.log.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn send_command(&mut self, command: &str) -> bool {
        if let Some(stdin) = self.child.stdin.as_mut() {
            if writeln!(stdin, "{}", command).is_ok() && stdin.flush().is_ok() {
                return true;
            }
        }
        false
    }

    #[cfg(unix)]
    fn signal(&self, signal: i32) {
        unsafe {
            libc::kill(self.child.id() as i32, signal);
        }
    }

    #[cfg(not(unix))]
    fn signal(&self, _signal: i32) {}

    /// Send SIGTERM, wait up to `grace`, then SIGKILL.
    fn terminate(&mut self, grace: Duration) -> Option<ExitStatus> {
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
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => return None,
            }
        }
    }

    fn join_readers(&mut self) {
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Sleep in short slices so retry delays cancel promptly on stop.
fn sleep_interruptible_retry(duration: Duration, stop_flag: &AtomicBool) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline && !stop_flag.load(Ordering::Relaxed) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    }
}

fn format_seen_messages(messages: &[u8]) -> String {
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

/// Run a full external capture session (hcxdumptool or bettercap), polling the
/// capture file through hcxpcapngtool until a valid target hash is found, the
/// process exits, or the stop flag is set.
///
/// When `cfg.cycle_timeout` is set for an active hcxdumptool target capture,
/// the session is split into wifite-style retry cycles: each cycle launches
/// hcxdumptool (which performs an association/PMKID + deauthentication round
/// and sniffs the reply), then is stopped after the cycle timeout and
/// re-launched if no complete hash was harvested. This keeps the one-click
/// capture actively retrying instead of parking on hcxdumptool's 10-minute
/// watchdog after a single unsuccessful round.
pub fn run_external_session<F>(
    cfg: &ExternalSessionConfig,
    stop_flag: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<ExternalOutcome, AetherError>
where
    F: FnMut(ExternalProgress),
{
    let engine = cfg.engine;
    if !engine.is_external() {
        return Err(AetherError::CaptureError(
            "run_external_session called with native engine".into(),
        ));
    }

    let capture_path = PathBuf::from(&cfg.output_capture_path);
    let hash_path = PathBuf::from(&cfg.hash_file_path);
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

    let engine_label = engine.label();
    // Compile the target BPF filter once for the whole session.
    let mut bpf_file: Option<PathBuf> = None;
    if engine == ResolvedEngine::Hcxdumptool {
        if let Some(hex) = &cfg.target_bssid_hex {
            bpf_file = compile_target_bpf(hex);
        }
    }

    // Retry cycles only apply to active targeted hcxdumptool captures; passive
    // listening, bettercap, and target-less captures keep single-process
    // semantics (bettercap already re-sends deauth on its own interval).
    let retry_enabled = engine == ResolvedEngine::Hcxdumptool
        && !cfg.passive
        && cfg.cycle_timeout.is_some()
        && cfg.target_bssid_hex.is_some();

    let started = Instant::now();
    let mut attempt: u32 = 0;
    let mut deauth_bursts: u32 = 0;
    let mut final_hashes: Vec<WpaHashLine> = Vec::new();
    let mut final_pcap_path: Option<String> = None;
    let mut stopped = false;
    let mut last_stderr_tail = String::new();
    let mut last_exit_status: Option<ExitStatus> = None;
    let mut last_conversion_error: Option<String> = None;
    let mut quick_failures: u32 = 0;
    let mut session_timed_out = false;

    loop {
        if stop_flag.load(Ordering::Relaxed) {
            stopped = true;
            break;
        }

        attempt = attempt.saturating_add(1);

        // Fresh capture + hash outputs per cycle: hcxdumptool refuses to
        // overwrite an existing capture file and hcxpcapngtool appends.
        let _ = std::fs::remove_file(&capture_path);
        let _ = std::fs::remove_file(&hash_path);

        let cmd = match engine {
            ResolvedEngine::Hcxdumptool => {
                let spec = HcxdumptoolSpec {
                    interface: cfg.interface.clone(),
                    output_capture: cfg.output_capture_path.clone(),
                    channel: cfg.channel,
                    frequency_mhz: cfg.frequency_mhz,
                    target_bssid_hex: cfg.target_bssid_hex.clone(),
                    bpf_file: bpf_file.clone(),
                    passive: cfg.passive,
                    exit_on_eapol: true,
                };
                let args = build_hcxdumptool_args(&spec);
                info!(
                    "Launching hcxdumptool (attempt {}): hcxdumptool {}",
                    attempt,
                    args.join(" ")
                );
                let mut cmd = Command::new("hcxdumptool");
                cmd.args(&args);
                cmd
            }
            ResolvedEngine::Bettercap => {
                let args = build_bettercap_args(&cfg.interface);
                info!("Launching bettercap: bettercap {}", args.join(" "));
                let mut cmd = Command::new("bettercap");
                cmd.args(&args);
                cmd
            }
            ResolvedEngine::Native => unreachable!(),
        };

        let ch_suffix = cfg
            .channel
            .filter(|&c| c > 0)
            .map(|c| format!(" (CH {})", channel_spec(c, cfg.frequency_mhz)))
            .unwrap_or_default();
        if attempt == 1 {
            on_progress(ExternalProgress {
                phase: "setup".into(),
                message: format!(
                    "Launching {} on {}{}…",
                    engine_label, cfg.interface, ch_suffix
                ),
                progress: 0.25,
                attempt: 0,
                messages_seen: Vec::new(),
                eapol_frames: 0,
                clients: Vec::new(),
                pmkid: None,
                hash_file: None,
            });
        } else {
            on_progress(ExternalProgress {
                phase: "deauth".into(),
                message: format!(
                    "Attempt {}: launching {} active deauth/association round on {}{} (retry)…",
                    attempt, engine_label, cfg.interface, ch_suffix
                ),
                progress: 0.35,
                attempt,
                messages_seen: hashes_messages(&final_hashes),
                eapol_frames: 0,
                clients: Vec::new(),
                pmkid: hashes_pmkid(&final_hashes),
                hash_file: if final_hashes.is_empty() {
                    None
                } else {
                    Some(cfg.hash_file_path.clone())
                },
            });
        }

        let label = if engine == ResolvedEngine::Hcxdumptool {
            "hcxdumptool"
        } else {
            "bettercap"
        };
        let mut piped = match PipedChild::spawn(cmd, label) {
            Ok(p) => p,
            Err(e) => {
                if attempt > 1 {
                    warn!(
                        "Could not relaunch {} on retry attempt {}: {}",
                        engine_label, attempt, e
                    );
                    last_stderr_tail = e.to_string();
                    break;
                }
                if let Some(ref bpf) = bpf_file {
                    let _ = std::fs::remove_file(bpf);
                }
                return Err(e);
            }
        };

        // bettercap is driven over stdin (interactive readline).
        if engine == ResolvedEngine::Bettercap {
            let bootstrap = build_bettercap_bootstrap(
                &cfg.output_capture_path,
                cfg.target_bssid_display.as_deref(),
                cfg.passive,
            );
            for line in bootstrap {
                piped.send_command(&line);
            }
            if let Some(stdin) = piped.child.stdin.as_mut() {
                let _ = stdin.flush();
            }
        }

        let cycle_started = Instant::now();
        let mut last_probe = cycle_started;
        let mut last_emit = cycle_started - Duration::from_secs(1);
        let mut last_deauth = cycle_started;
        let mut cycle_hashes: Vec<WpaHashLine> = Vec::new();
        let mut cycle_complete = false;
        let mut cycle_timed_out = false;
        let mut exited_status: Option<ExitStatus> = None;
        let mut last_pcap_size: u64 = 0;

        loop {
            if stop_flag.load(Ordering::Relaxed) {
                stopped = true;
                break;
            }
            if let Some(limit) = cfg.session_timeout {
                if started.elapsed() >= limit {
                    session_timed_out = true;
                    break;
                }
            }
            match piped.child.try_wait() {
                Ok(Some(status)) => {
                    exited_status = Some(status);
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    warn!("Failed polling {} process: {}", engine_label, e);
                    break;
                }
            }

            // bettercap: periodically re-send targeted deauth bursts.
            if engine == ResolvedEngine::Bettercap && !cfg.passive {
                if let Some(bssid) = &cfg.target_bssid_display {
                    let interval = cfg.deauth_interval.max(Duration::from_millis(800));
                    if last_deauth.elapsed() >= interval {
                        piped.send_command(&format!("wifi.deauth {}", bssid));
                        deauth_bursts = deauth_bursts.saturating_add(1);
                        last_deauth = Instant::now();
                        on_progress(ExternalProgress {
                            phase: "deauth".into(),
                            message: format!(
                                "Attempt {}: bettercap deauth burst → {}",
                                deauth_bursts, bssid
                            ),
                            progress: 0.4,
                            attempt: deauth_bursts,
                            messages_seen: hashes_messages(&final_hashes),
                            eapol_frames: 0,
                            clients: Vec::new(),
                            pmkid: hashes_pmkid(&final_hashes),
                            hash_file: if final_hashes.is_empty() {
                                None
                            } else {
                                Some(cfg.hash_file_path.clone())
                            },
                        });
                    }
                }
            }

            // hcxdumptool active retry cycle: stop this round after the cycle
            // timeout so the outer loop relaunches with a fresh deauth burst.
            if retry_enabled {
                if let Some(limit) = cfg.cycle_timeout {
                    if cycle_started.elapsed() >= limit {
                        cycle_timed_out = true;
                        break;
                    }
                }
            }

            // Poll the capture through hcxpcapngtool for a crackable target hash.
            if last_probe.elapsed() >= cfg.probe_interval && capture_path.exists() {
                last_probe = Instant::now();
                if let Ok(meta) = std::fs::metadata(&capture_path) {
                    last_pcap_size = meta.len();
                }
                if last_pcap_size > 0 {
                    match convert_capture_to_hashes(
                        &capture_path,
                        &hash_path,
                        cfg.target_bssid_hex.as_deref(),
                        cfg.target_essid_hex.as_deref(),
                    ) {
                        Ok(hashes) if !hashes.is_empty() => {
                            let complete = hashes.iter().any(|h| h.complete);
                            cycle_hashes = hashes;
                            if complete {
                                debug!(
                                    "{} produced a complete target hash for {} (attempt {})",
                                    engine_label, cfg.output_capture_path, attempt
                                );
                                cycle_complete = true;
                                break;
                            }
                        }
                        Ok(_) => {}
                        Err(e) => debug!("hcxpcapngtool probe failed: {}", e),
                    }
                }
            }

            if last_emit.elapsed() >= Duration::from_millis(750) {
                let elapsed = started.elapsed().as_secs();
                let cycle_elapsed = cycle_started.elapsed().as_secs_f32();
                let cycle_txt = cfg
                    .cycle_timeout
                    .filter(|_| retry_enabled)
                    .map(|limit| {
                        format!(
                            " · round {:.0}/{:.0}s",
                            cycle_elapsed,
                            limit.as_secs_f32()
                        )
                    })
                    .unwrap_or_default();
                let shown_attempt = if engine == ResolvedEngine::Hcxdumptool {
                    attempt
                } else {
                    deauth_bursts
                };
                on_progress(ExternalProgress {
                    phase: "capturing".into(),
                    message: format!(
                        "{} active on {}{} — waiting for handshake/PMKID ({}s elapsed{})…",
                        engine_label, cfg.interface, ch_suffix, elapsed, cycle_txt
                    ),
                    progress: (0.4 + (elapsed as f32 / 60.0).min(0.5)).min(0.9),
                    attempt: shown_attempt,
                    messages_seen: hashes_messages(&cycle_hashes),
                    eapol_frames: 0,
                    clients: Vec::new(),
                    pmkid: hashes_pmkid(&cycle_hashes),
                    hash_file: if cycle_hashes.is_empty() {
                        None
                    } else {
                        Some(cfg.hash_file_path.clone())
                    },
                });
                last_emit = Instant::now();
            }

            std::thread::sleep(Duration::from_millis(40));
        }

        if exited_status.is_none() {
            if engine == ResolvedEngine::Bettercap {
                piped.send_command("wifi.recon off");
                piped.send_command("quit");
                let deadline = Instant::now() + Duration::from_millis(600);
                while Instant::now() < deadline {
                    match piped.child.try_wait() {
                        Ok(Some(status)) => {
                            exited_status = Some(status);
                            break;
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                        Err(_) => break,
                    }
                }
            }
            if exited_status.is_none() {
                let grace = if cycle_complete
                    || cycle_hashes.iter().any(|h| h.complete)
                {
                    Duration::from_millis(1200)
                } else {
                    Duration::from_millis(800)
                };
                exited_status = piped.terminate(grace);
            }
        }
        piped.join_readers();
        let cycle_elapsed = cycle_started.elapsed();
        let stderr_tail = piped.tail();
        last_stderr_tail = stderr_tail;
        last_exit_status = exited_status;

        // Final conversion after the process has released the capture file.
        if capture_path.exists() {
            match convert_capture_to_hashes(
                &capture_path,
                &hash_path,
                cfg.target_bssid_hex.as_deref(),
                cfg.target_essid_hex.as_deref(),
            ) {
                Ok(hashes) if !hashes.is_empty() => cycle_hashes = hashes,
                Ok(_) => {}
                Err(e) => {
                    last_conversion_error = Some(e.to_string());
                }
            }
        }
        cycle_complete = cycle_complete || cycle_hashes.iter().any(|h| h.complete);
        let cycle_pcap = if capture_path.exists()
            && std::fs::metadata(&capture_path)
                .map(|m| m.len() > 0)
                .unwrap_or(false)
        {
            Some(cfg.output_capture_path.clone())
        } else {
            None
        };
        let cycle_had_data = cycle_pcap.is_some() || !cycle_hashes.is_empty();
        if cycle_pcap.is_some() {
            final_pcap_path = cycle_pcap;
        }
        // Keep a complete hash set above everything else; otherwise keep the
        // latest non-empty partial set for progress/exhausted reporting.
        if !cycle_hashes.is_empty()
            && (cycle_complete || !final_hashes.iter().any(|h| h.complete))
        {
            final_hashes = cycle_hashes.clone();
        }

        if cycle_complete || stopped || session_timed_out || !retry_enabled {
            break;
        }

        if let Some(max) = cfg.max_attempts {
            if max > 0 && attempt >= max {
                break;
            }
        }

        // If the tool dies almost instantly without capturing anything (broken
        // driver, interface busy, bad BPF), don't spin forever: surface the
        // failure so Auto mode can fall back to the native engine.
        if exited_status.is_some() {
            let fatal = summarize_tool_failure(&last_stderr_tail).is_some();
            let quick = cycle_elapsed < Duration::from_secs(3) && !cycle_had_data;
            if fatal && quick {
                quick_failures = quick_failures.saturating_add(1);
                if quick_failures >= 2 {
                    break;
                }
            } else if !cycle_had_data && cycle_elapsed < Duration::from_secs(1) {
                quick_failures = quick_failures.saturating_add(1);
                if quick_failures >= 3 {
                    break;
                }
            } else {
                quick_failures = 0;
            }
        } else {
            quick_failures = 0;
        }

        let seen = hashes_messages(&final_hashes);
        let limit_txt = cfg
            .max_attempts
            .map(|m| format!("/{}", m))
            .unwrap_or_else(|| "/∞".to_string());
        on_progress(ExternalProgress {
            phase: "waiting".into(),
            message: format!(
                "Attempt {}{}: no complete handshake/PMKID yet (round {:.1}s{}, seen: {}) — retrying deauth in {}ms…",
                attempt,
                limit_txt,
                cycle_elapsed.as_secs_f32(),
                if cycle_timed_out { ", timed out" } else { "" },
                format_seen_messages(&seen),
                cfg.retry_delay.as_millis()
            ),
            progress: 0.35,
            attempt,
            messages_seen: seen,
            eapol_frames: 0,
            clients: Vec::new(),
            pmkid: hashes_pmkid(&final_hashes),
            hash_file: if final_hashes.is_empty() {
                None
            } else {
                Some(cfg.hash_file_path.clone())
            },
        });
        sleep_interruptible_retry(cfg.retry_delay, &stop_flag);
    }

    if let Some(ref bpf) = bpf_file {
        // Best-effort cleanup of the temporary BPF filter file.
        let _ = std::fs::remove_file(bpf);
    }

    let complete = final_hashes.iter().any(|h| h.complete);
    let pmkid = hashes_pmkid(&final_hashes);
    let messages_seen = hashes_messages(&final_hashes);
    if !final_hashes.is_empty() {
        let _ = rewrite_hash_file(&hash_path, &final_hashes);
    }
    let hash_file = if final_hashes.is_empty() {
        None
    } else {
        Some(cfg.hash_file_path.clone())
    };
    let pcap_path = final_pcap_path.or_else(|| {
        if capture_path.exists()
            && std::fs::metadata(&capture_path)
                .map(|m| m.len() > 0)
                .unwrap_or(false)
        {
            Some(cfg.output_capture_path.clone())
        } else {
            None
        }
    });
    let error = if !complete && !stopped {
        let reason = if session_timed_out {
            Some(format!(
                "capture timeout reached after {}s without a complete handshake/PMKID",
                cfg.session_timeout.map(|d| d.as_secs()).unwrap_or(0)
            ))
        } else {
            match summarize_tool_failure(&last_stderr_tail) {
                Some(fatal) => Some(fatal),
                None if retry_enabled => Some(format!(
                    "no complete handshake/PMKID after {} attempt(s) ({})",
                    attempt,
                    format_seen_messages(&messages_seen)
                )),
                None => last_exit_status
                    .and_then(|status| {
                        let code = status.code().unwrap_or(-1);
                        Some(if code == 0 {
                            format!("{} exited without producing a crackable hash", engine_label)
                        } else {
                            format!("{} exited with status {}", engine_label, code)
                        })
                    })
                    .or(last_conversion_error),
            }
        };
        Some(
            reason
                .unwrap_or_else(|| format!("{} ended without a crackable handshake", engine_label)),
        )
    } else {
        None
    };

    let attempts = if engine == ResolvedEngine::Hcxdumptool {
        attempt
    } else {
        deauth_bursts
    };

    Ok(ExternalOutcome {
        complete,
        pcap_path,
        hash_file,
        hashes: final_hashes,
        pmkid,
        messages_seen,
        attempts,
        stopped,
        error,
        stderr_tail: last_stderr_tail,
        elapsed: started.elapsed(),
    })
}

// ─────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_engine_names() {
        assert_eq!(AuditEngine::parse(None).unwrap(), AuditEngine::Auto);
        assert_eq!(AuditEngine::parse(Some("auto")).unwrap(), AuditEngine::Auto);
        assert_eq!(
            AuditEngine::parse(Some("hcxdumptool")).unwrap(),
            AuditEngine::Hcxdumptool
        );
        assert_eq!(
            AuditEngine::parse(Some("native")).unwrap(),
            AuditEngine::Native
        );
        assert_eq!(
            AuditEngine::parse(Some("bettercap")).unwrap(),
            AuditEngine::Bettercap
        );
        assert!(AuditEngine::parse(Some("bogus")).is_err());
    }

    #[test]
    fn resolves_auto_preference_and_fallbacks() {
        // resolve_engine probes the host; test the pure prerequisites instead.
        assert!(hcxdumptool_compatible(&ToolVersion {
            installed: true,
            version: Some("7.1.2".into()),
            major: Some(7),
        }));
        assert!(!hcxdumptool_compatible(&ToolVersion {
            installed: true,
            version: Some("6.3.0".into()),
            major: Some(6),
        }));
        assert!(!hcxdumptool_compatible(&ToolVersion::default()));
    }

    #[test]
    fn parses_versions_and_major() {
        assert_eq!(
            extract_version_token("hcxdumptool 7.1.2 (C) 2026 ZeroBeat"),
            Some("7.1.2".into())
        );
        assert_eq!(extract_version_token("v8.1.0"), Some("v8.1.0".into()));
        assert_eq!(
            extract_version_token("bettercap v2.32.0 (built for linux amd64)"),
            Some("v2.32.0".into())
        );
        assert_eq!(parse_major_version("v8.1.0"), Some(8));
        assert_eq!(parse_major_version("7.1.2"), Some(7));
        assert_eq!(parse_major_version("nope"), None);
    }

    #[test]
    fn channel_spec_uses_band_suffix() {
        assert_eq!(channel_spec(1, None), "1a");
        assert_eq!(channel_spec(6, Some(2437)), "6a");
        assert_eq!(channel_spec(36, None), "36b");
        assert_eq!(channel_spec(149, Some(5745)), "149b");
        assert_eq!(channel_spec(5, Some(5975)), "5c");
        assert_eq!(channel_spec(233, None), "233c");
        // 6 GHz channel 6 must not be mistaken for 2.4 GHz when frequency known.
        assert_eq!(channel_spec(6, Some(5975)), "6c");
    }

    #[test]
    fn builds_hcxdumptool_args_active_targeted() {
        let spec = HcxdumptoolSpec {
            interface: "wlan0".into(),
            output_capture: "/tmp/out.pcapng".into(),
            channel: Some(36),
            frequency_mhz: Some(5180),
            target_bssid_hex: Some("aabbccddeeff".into()),
            bpf_file: Some(PathBuf::from("/tmp/aether-audit/target_aabbccddeeff.bpf")),
            passive: false,
            exit_on_eapol: true,
        };
        let args = build_hcxdumptool_args(&spec);
        assert!(args.windows(2).any(|w| w == ["-i", "wlan0"]));
        assert!(args.windows(2).any(|w| w == ["-w", "/tmp/out.pcapng"]));
        assert!(args.windows(2).any(|w| w == ["-c", "36b"]));
        assert!(args.iter().any(|a| a == "--rds=0"));
        assert!(args
            .iter()
            .any(|a| a == "--bpf=/tmp/aether-audit/target_aabbccddeeff.bpf"));
        assert!(args.iter().any(|a| a == "--exitoneapol=7"));
        assert!(!args.iter().any(|a| a == "--associationmax=0"));
    }

    #[test]
    fn builds_hcxdumptool_args_passive_and_without_bpf() {
        let spec = HcxdumptoolSpec {
            interface: "wlan0mon".into(),
            output_capture: "/tmp/out.pcapng".into(),
            channel: None,
            frequency_mhz: None,
            target_bssid_hex: Some("aabbccddeeff".into()),
            bpf_file: None,
            passive: true,
            exit_on_eapol: true,
        };
        let args = build_hcxdumptool_args(&spec);
        for flag in HCXDUMPTOOL_PASSIVE_OPTIONS {
            assert!(args.iter().any(|a| a == flag));
        }
        // No BPF filter with a target means no --exitoneapol (avoid stopping
        // on another network's handshake).
        assert!(!args.iter().any(|a| a.starts_with("--exitoneapol")));
        assert!(!args.iter().any(|a| a == "-c"));
        assert!(args.iter().any(|a| a == "-F"));
    }

    #[test]
    fn passive_global_capture_can_exit_on_eapol() {
        let spec = HcxdumptoolSpec {
            interface: "wlan0".into(),
            output_capture: "/tmp/out.pcapng".into(),
            channel: Some(6),
            frequency_mhz: Some(2437),
            target_bssid_hex: None,
            bpf_file: None,
            passive: true,
            exit_on_eapol: true,
        };
        let args = build_hcxdumptool_args(&spec);
        assert!(args.iter().any(|a| a == "--exitoneapol=7"));
        assert!(args.windows(2).any(|w| w == ["-c", "6a"]));
    }

    #[test]
    fn parses_wpa_handshake_hash_line() {
        let line = "WPA*02*0240227a5d4a4f6d3b2c1a0f9e8d7c6b*aa:bb:cc:dd:ee:ff*021122334455*4d794e6574*0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20*0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20*00";
        let parsed = parse_wpa_hash_line(line).expect("valid WPA*02 line");
        assert_eq!(parsed.kind, "handshake");
        assert_eq!(parsed.hash_type, "02");
        assert_eq!(parsed.bssid.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(parsed.bssid_hex.as_deref(), Some("aabbccddeeff"));
        assert_eq!(parsed.essid, "MyNet");
        assert_eq!(parsed.essid_hex, "4d794e6574");
        assert_eq!(parsed.message_pair, Some(0));
        assert_eq!(parsed.messages_seen, vec![1, 2]);
        assert!(parsed.complete);
        assert!(hash_line_matches(
            line,
            Some("AA:BB:CC:DD:EE:FF"),
            Some("4d794e6574")
        ));
        assert!(!hash_line_matches(line, Some("11:22:33:44:55:66"), None));
        assert!(!hash_line_matches(line, None, Some("4f74686572")));
    }

    #[test]
    fn parses_pmkid_hash_line() {
        let line =
            "WPA*01*0102030405060708090a0b0c0d0e0f10*aabbccddeeff*021122334455*4d794e6574***";
        let parsed = parse_wpa_hash_line(line).expect("valid WPA*01 line");
        assert_eq!(parsed.kind, "pmkid");
        assert_eq!(parsed.value, "0102030405060708090a0b0c0d0e0f10");
        assert_eq!(
            parsed.pmkid.as_deref(),
            Some("0102030405060708090a0b0c0d0e0f10")
        );
        assert!(parsed.mic.is_none());
        assert!(parsed.complete);
        assert!(parsed.messages_seen.is_empty());
    }

    #[test]
    fn rejects_malformed_hash_lines() {
        assert!(parse_wpa_hash_line("").is_none());
        assert!(parse_wpa_hash_line("WPA*02*abc*notamac*").is_none());
        assert!(parse_wpa_hash_line("FOO*02*abc*aabbccddeeff*021122334455*4d794e6574").is_none());
        assert!(parse_wpa_hash_line("hello world").is_none());
    }

    #[test]
    fn message_pair_mapping() {
        assert_eq!(message_pair_messages(0), (vec![1, 2], true));
        assert_eq!(message_pair_messages(1), (vec![1, 4], true));
        assert_eq!(message_pair_messages(2), (vec![2, 3], true));
        assert_eq!(message_pair_messages(0x10), (vec![1, 2], true));
        assert_eq!(message_pair_messages(4), (vec![3, 4], false));
    }

    #[test]
    fn builds_bettercap_commands() {
        let args = build_bettercap_args("wlan0");
        assert!(args.windows(2).any(|w| w == ["--iface", "wlan0"]));
        let cmds = build_bettercap_bootstrap("/tmp/shake.pcap", Some("AA:BB:CC:DD:EE:FF"), false);
        assert!(cmds
            .iter()
            .any(|c| c == "set wifi.handshakes.file /tmp/shake.pcap"));
        assert!(cmds.iter().any(|c| c == "wifi.recon on"));
        assert!(cmds.iter().any(|c| c == "wifi.deauth AA:BB:CC:DD:EE:FF"));

        let passive = build_bettercap_bootstrap("/tmp/shake.pcap", Some("AA:BB:CC:DD:EE:FF"), true);
        assert!(!passive.iter().any(|c| c.starts_with("wifi.deauth")));
    }

    #[test]
    fn normalizes_mac_hex() {
        assert_eq!(
            normalize_mac_hex("AA:BB:CC:DD:EE:FF").as_deref(),
            Some("aabbccddeeff")
        );
        assert_eq!(
            format_mac_from_hex("aabbccddeeff").as_deref(),
            Some("AA:BB:CC:DD:EE:FF")
        );
        assert!(normalize_mac_hex("nope").is_none());
    }
}
