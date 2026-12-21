//! Post-processing helpers for captured WPA handshakes/PMKIDs:
//! hashcat (mode 22000) command building, live status parsing, GPU/wordlist
//! discovery and cracked-result parsing.

use super::external_audit;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrackDevice {
    pub name: String,
    pub vendor: Option<String>,
    /// `"GPU"`, `"CPU"`, etc.
    pub kind: String,
    pub is_gpu: bool,
    pub memory_mb: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WordlistOption {
    pub label: String,
    pub path: String,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuleOption {
    pub label: String,
    pub path: String,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HashcatCrackOptions {
    /// `wordlist` (default), `mask`, `hybrid_wordlist_mask`, `hybrid_mask_wordlist`.
    #[serde(default)]
    pub attack_mode: String,
    /// Path to a hashcat `.rule` file (optional, wordlist modes only).
    #[serde(default)]
    pub rule_file: Option<String>,
    /// Mask pattern for mask/hybrid attacks, e.g. `?u?l?l?l?l?d?d?s`.
    #[serde(default)]
    pub mask: Option<String>,
    /// Custom charset 1 (`-1`), e.g. `?l?u?d?s` or literal characters.
    #[serde(default)]
    pub custom_charset1: Option<String>,
    /// Enable `--increment` (length ramp) for mask/hybrid attacks.
    #[serde(default)]
    pub increment: bool,
    #[serde(default)]
    pub increment_min: Option<u8>,
    #[serde(default)]
    pub increment_max: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashcatAttackMode {
    Wordlist,
    Mask,
    HybridWordlistMask,
    HybridMaskWordlist,
}

impl HashcatAttackMode {
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        let normalized = value
            .unwrap_or("wordlist")
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_");
        match normalized.as_str() {
            "" | "wordlist" | "straight" | "rules" | "0" => Ok(Self::Wordlist),
            "mask" | "brute" | "bruteforce" | "brute_force" | "3" => Ok(Self::Mask),
            "hybrid_wordlist_mask" | "wordlist_mask" | "hybrid" | "6" => {
                Ok(Self::HybridWordlistMask)
            }
            "hybrid_mask_wordlist" | "mask_wordlist" | "7" => Ok(Self::HybridMaskWordlist),
            other => Err(format!(
                "Unsupported hashcat attack mode '{}'. Use wordlist, mask, hybrid_wordlist_mask, or hybrid_mask_wordlist.",
                other
            )),
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Wordlist => "0",
            Self::Mask => "3",
            Self::HybridWordlistMask => "6",
            Self::HybridMaskWordlist => "7",
        }
    }

    pub fn needs_wordlist(self) -> bool {
        !matches!(self, Self::Mask)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Wordlist => "wordlist",
            Self::Mask => "mask",
            Self::HybridWordlistMask => "hybrid wordlist + mask",
            Self::HybridMaskWordlist => "hybrid mask + wordlist",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrackEnvironment {
    pub hashcat_installed: bool,
    pub hashcat_version: Option<String>,
    pub hcxpcapngtool_installed: bool,
    pub devices: Vec<CrackDevice>,
    pub wordlists: Vec<WordlistOption>,
    pub rules: Vec<RuleOption>,
    pub has_gpu: bool,
    /// Directory providing NVIDIA NVRTC (`libnvrtc.so`) to hashcat's CUDA
    /// backend, when one is needed/found (WSL2 exposes `libcuda` but no NVRTC).
    pub nvrtc_lib_dir: Option<String>,
    /// Actionable diagnostic when hashcat runs without a GPU backend.
    pub gpu_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrackedEntry {
    pub hash: String,
    pub plaintext: String,
}

// ─────────────────────────────────────────────────
// Paths
// ─────────────────────────────────────────────────

/// Sidecar hashcat mode-22000 file path for a capture (same stem, `.22000`).
pub fn hash_file_for_capture(capture_path: &str) -> String {
    Path::new(capture_path)
        .with_extension("22000")
        .to_string_lossy()
        .to_string()
}

/// Sidecar cracked-results file for a `.22000` hash file.
pub fn cracked_file_for_hash(hash_file: &str) -> String {
    Path::new(hash_file)
        .with_extension("cracked.txt")
        .to_string_lossy()
        .to_string()
}

// ─────────────────────────────────────────────────
// WSL2 / CUDA NVRTC discovery
// ─────────────────────────────────────────────────
//
// On WSL2 the NVIDIA driver exposes `libcuda.so.1`, but not a CUDA toolkit
// (NVRTC) or an NVIDIA OpenCL ICD. Hashcat's CUDA backend dynamically loads
// `libnvrtc.so` to JIT-compile its kernels; without it hashcat silently falls
// back to whatever OpenCL platform exists (usually PoCL CPU only). When we
// find NVRTC in a non-standard location (e.g. `~/.local/lib/nvrtc`) we prepend
// it to `LD_LIBRARY_PATH` for hashcat child processes.

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NvrtcRuntime {
    /// Directories to prepend to `LD_LIBRARY_PATH` for hashcat.
    pub lib_dirs: Vec<PathBuf>,
    /// Directory reported to the UI as providing NVRTC.
    pub nvrtc_dir: Option<PathBuf>,
}

fn dir_has_libnvrtc(dir: &Path) -> bool {
    dir.join("libnvrtc.so").is_file()
}

fn find_versioned_nvrtc(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("libnvrtc.so."))
        })
        .collect();
    candidates.sort();
    candidates.pop()
}

fn nvrtc_shim_dir() -> Option<PathBuf> {
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(
            PathBuf::from(data_home)
                .join("aether-wifi")
                .join("native-libs"),
        );
    }
    std::env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("aether-wifi")
            .join("native-libs")
    })
}

/// Make `libnvrtc.so` resolvable in a writable user directory by symlinking a
/// versioned `libnvrtc.so.<major>` found in a system CUDA directory.
#[cfg(unix)]
fn ensure_nvrtc_shim(shim_dir: &Path, versioned: &Path) -> bool {
    if std::fs::create_dir_all(shim_dir).is_err() {
        return false;
    }
    let link = shim_dir.join("libnvrtc.so");
    if link.is_file() {
        return true;
    }
    if link.symlink_metadata().is_ok() {
        let _ = std::fs::remove_file(&link);
    }
    std::os::unix::fs::symlink(versioned, &link).is_ok() || link.is_file()
}

#[cfg(not(unix))]
fn ensure_nvrtc_shim(_shim_dir: &Path, _versioned: &Path) -> bool {
    false
}

fn candidate_nvrtc_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !path.as_os_str().is_empty() && path.is_dir() && !dirs.contains(&path) {
            dirs.push(path);
        }
    };

    if let Some(override_dirs) = std::env::var_os("AETHER_NVRTC_LIB_DIR") {
        for dir in std::env::split_paths(&override_dirs) {
            push(dir);
        }
    }
    if let Some(ld_dirs) = std::env::var_os("LD_LIBRARY_PATH") {
        for dir in std::env::split_paths(&ld_dirs) {
            push(dir);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        push(home.join(".local/lib/nvrtc"));
        push(home.join(".local/lib/aether-wifi/nvrtc"));
        push(home.join(".local/lib/aether/nvrtc"));
        push(home.join(".local/share/aether-wifi/nvrtc"));
    }

    push(PathBuf::from("/usr/local/cuda/lib64"));
    push(PathBuf::from("/usr/local/cuda/targets/x86_64-linux/lib"));
    push(PathBuf::from("/usr/local/cuda/targets/aarch64-linux/lib"));
    if let Ok(entries) = std::fs::read_dir("/usr/local") {
        let mut cuda_dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("cuda"))
            })
            .collect();
        // Newest toolkit first (lexicographic on cuda-13.5 / cuda-12.8 works).
        cuda_dirs.sort();
        cuda_dirs.reverse();
        for cuda in cuda_dirs {
            push(cuda.join("lib64"));
            push(cuda.join("targets/x86_64-linux/lib"));
            push(cuda.join("targets/aarch64-linux/lib"));
        }
    }
    push(PathBuf::from("/opt/cuda/lib64"));
    push(PathBuf::from("/opt/nvidia/nvrtc/lib"));
    push(PathBuf::from("/usr/local/lib/nvrtc"));
    push(PathBuf::from("/usr/local/lib"));
    push(PathBuf::from("/usr/lib/x86_64-linux-gnu"));
    push(PathBuf::from("/usr/lib/aarch64-linux-gnu"));
    push(PathBuf::from("/usr/lib64"));
    dirs
}

/// Locate a usable NVRTC (`libnvrtc.so`) for hashcat's CUDA backend.
pub fn detect_nvrtc_runtime() -> NvrtcRuntime {
    let Some(shim_dir) = nvrtc_shim_dir() else {
        for dir in candidate_nvrtc_dirs() {
            if dir_has_libnvrtc(&dir) {
                return NvrtcRuntime {
                    lib_dirs: vec![dir.clone()],
                    nvrtc_dir: Some(dir),
                };
            }
        }
        return NvrtcRuntime::default();
    };

    for dir in candidate_nvrtc_dirs() {
        if dir_has_libnvrtc(&dir) {
            return NvrtcRuntime {
                lib_dirs: vec![dir.clone()],
                nvrtc_dir: Some(dir),
            };
        }
        if let Some(versioned) = find_versioned_nvrtc(&dir) {
            if ensure_nvrtc_shim(&shim_dir, &versioned) {
                let mut lib_dirs = vec![shim_dir.clone()];
                if dir != shim_dir {
                    // Keep the original directory too so libnvrtc-builtins and
                    // the SONAME symlinks next to the real library resolve.
                    lib_dirs.push(dir.clone());
                }
                return NvrtcRuntime {
                    lib_dirs,
                    nvrtc_dir: Some(dir),
                };
            }
        }
    }
    NvrtcRuntime::default()
}

/// Environment overrides needed so hashcat can load NVRTC via `LD_LIBRARY_PATH`.
pub fn hashcat_env(runtime: &NvrtcRuntime) -> Vec<(String, String)> {
    if runtime.lib_dirs.is_empty() {
        return Vec::new();
    }
    let mut paths = runtime.lib_dirs.clone();
    if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH") {
        for path in std::env::split_paths(&existing) {
            if !path.as_os_str().is_empty() && !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    match std::env::join_paths(paths) {
        Ok(joined) => vec![(
            "LD_LIBRARY_PATH".to_string(),
            joined.to_string_lossy().into_owned(),
        )],
        Err(_) => Vec::new(),
    }
}

/// Configure a `Command` to launch hashcat with the discovered NVRTC runtime.
pub fn configure_hashcat_command(cmd: &mut Command) {
    let runtime = detect_nvrtc_runtime();
    for (key, value) in hashcat_env(&runtime) {
        cmd.env(key, value);
    }
}

// ─────────────────────────────────────────────────
// Device / wordlist discovery
// ─────────────────────────────────────────────────

fn parse_memory_mb(value: &str) -> Option<u64> {
    let first = value.split_whitespace().next()?;
    let num: u64 = first.parse().ok()?;
    let lower = value.to_ascii_lowercase();
    if lower.contains("gb") {
        Some(num * 1024)
    } else if lower.contains("mb") {
        Some(num)
    } else if lower.contains("kb") {
        Some(num / 1024)
    } else {
        Some(num)
    }
}

fn push_parsed_device(devices: &mut Vec<CrackDevice>, current: &mut Option<CrackDevice>) {
    if let Some(device) = current.take() {
        if !device.name.is_empty() {
            devices.push(device);
        }
    }
}

/// Parse `hashcat -I -m 22000` / `hashcat -I` backend device output.
///
/// Handles both OpenCL sections (which carry a `Type: GPU|CPU` line) and CUDA
/// sections (which have no `Type` line; every CUDA device is an NVIDIA GPU).
pub fn parse_hashcat_devices(output: &str) -> Vec<CrackDevice> {
    let mut devices = Vec::new();
    let mut current: Option<CrackDevice> = None;
    let mut section: Option<&'static str> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        // Track backend sections so CUDA devices (no `Type` field) are still
        // classified as GPUs.
        if line.eq_ignore_ascii_case("CUDA Info:") {
            push_parsed_device(&mut devices, &mut current);
            section = Some("CUDA");
            continue;
        }
        if line.eq_ignore_ascii_case("OpenCL Info:") {
            push_parsed_device(&mut devices, &mut current);
            section = Some("OpenCL");
            continue;
        }
        if line.eq_ignore_ascii_case("HIP Info:") {
            push_parsed_device(&mut devices, &mut current);
            section = Some("HIP");
            continue;
        }
        if line.eq_ignore_ascii_case("Metal Info:") {
            push_parsed_device(&mut devices, &mut current);
            section = Some("Metal");
            continue;
        }

        // A new device starts at "Backend Device ID #01" or "Device ID #01".
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("backend device id #") || lower.starts_with("device id #") {
            push_parsed_device(&mut devices, &mut current);
            let is_cuda = section == Some("CUDA");
            current = Some(CrackDevice {
                name: String::new(),
                vendor: is_cuda.then(|| "NVIDIA".to_string()),
                kind: if is_cuda {
                    "GPU (CUDA)".into()
                } else {
                    "Unknown".into()
                },
                is_gpu: is_cuda,
                memory_mb: None,
            });
            continue;
        }
        let Some(ref mut device) = current else {
            continue;
        };
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_end_matches('.').trim();
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key {
            "Type" => {
                device.kind = value.to_ascii_uppercase();
                device.is_gpu = device.kind.contains("GPU");
            }
            "Vendor" => {
                device.vendor = Some(value.to_string());
            }
            "Name" => {
                device.name = value.to_string();
            }
            "Memory.Total" | "Memory Total" => {
                device.memory_mb = parse_memory_mb(value);
            }
            _ => {}
        }
    }
    push_parsed_device(&mut devices, &mut current);
    devices
}

fn collect_wordlist_dir(
    dir: &Path,
    label_prefix: &str,
    out: &mut Vec<WordlistOption>,
    seen: &mut HashSet<String>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "txt" | "lst" | "dict") {
            continue;
        }
        let canonical = std::fs::canonicalize(&path)
            .unwrap_or_else(|_| path.clone())
            .to_string_lossy()
            .to_string();
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("wordlist")
            .to_string();
        let label = if label_prefix.is_empty() {
            name
        } else {
            format!("{}/{}", label_prefix, name)
        };
        out.push(WordlistOption {
            label,
            path: canonical,
            size_bytes: Some(meta.len()),
        });
    }
}

/// Discover usable wordlists on the host (rockyou, wordlists dirs, seclists).
pub fn list_wordlists() -> Vec<WordlistOption> {
    let mut result: Vec<WordlistOption> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut roots: Vec<(PathBuf, &str)> =
        vec![(PathBuf::from("/usr/share/wordlists"), "wordlists")];
    let seclists = PathBuf::from("/usr/share/seclists/Passwords");
    if seclists.is_dir() {
        roots.push((
            seclists.join("Common-Credentials"),
            "seclists/Common-Credentials",
        ));
        roots.push((
            seclists.join("Leaked-Databases"),
            "seclists/Leaked-Databases",
        ));
        roots.push((seclists.join("Books"), "seclists/Books"));
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home);
        roots.push((home.join("wordlists"), "~/wordlists"));
        roots.push((home.join(".wordlists"), "~/.wordlists"));
    }
    roots.push((PathBuf::from("/opt/wordlists"), "opt/wordlists"));

    for (dir, prefix) in &roots {
        collect_wordlist_dir(dir, prefix, &mut result, &mut seen);
    }

    // Rockyou is the canonical first choice.
    result.sort_by(|a, b| {
        let a_rockyou = a.label.to_ascii_lowercase().contains("rockyou");
        let b_rockyou = b.label.to_ascii_lowercase().contains("rockyou");
        b_rockyou
            .cmp(&a_rockyou)
            .then_with(|| b.size_bytes.unwrap_or(0).cmp(&a.size_bytes.unwrap_or(0)))
    });
    result.truncate(40);
    result
}

const ELITE_RULE_PRIORITY: &[&str] = &[
    "best64.rule",
    "rockyou-30000.rule",
    "d3ad0ne.rule",
    "dive.rule",
    "generated.rule",
    "generated2.rule",
    "T0XlC.rule",
    "T0XlCv2.rule",
    "leetspeak.rule",
    "Incisive-leetspeak.rule",
    "unix-ninja-leetspeak.rule",
    "InsidePro-HashManager.rule",
    "InsidePro-PasswordsPro.rule",
    "toggles1.rule",
    "toggles2.rule",
    "toggles3.rule",
    "toggles4.rule",
    "toggles5.rule",
    "best66.rule",
    "specific.rule",
    "oscommerce.rule",
    "stacking58.rule",
    "top10_2025.rule",
    "combinator.rule",
];

fn rule_priority(label: &str) -> usize {
    ELITE_RULE_PRIORITY
        .iter()
        .position(|name| name.eq_ignore_ascii_case(label))
        .unwrap_or(usize::MAX)
}

fn collect_rules_in_dir(
    dir: &Path,
    root: &Path,
    out: &mut Vec<RuleOption>,
    seen: &mut HashSet<String>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            collect_rules_in_dir(&path, root, out, seen);
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let is_rule = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rule"));
        if !is_rule {
            continue;
        }
        let canonical = std::fs::canonicalize(&path)
            .unwrap_or_else(|_| path.clone())
            .to_string_lossy()
            .to_string();
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let label = path
            .strip_prefix(root)
            .ok()
            .and_then(|rel| rel.to_str())
            .map(|s| s.replace('\\', "/"))
            .or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "unknown.rule".to_string());
        out.push(RuleOption {
            label,
            path: canonical,
            size_bytes: Some(meta.len()),
        });
    }
}

/// Discover hashcat rule files installed on the host (including the "elite"
/// rule sets such as best64, rockyou-30000, d3ad0ne, dive, T0XlC, etc.).
pub fn list_rules() -> Vec<RuleOption> {
    let mut result: Vec<RuleOption> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut roots: Vec<PathBuf> = vec![
        PathBuf::from("/usr/share/hashcat/rules"),
        PathBuf::from("/usr/local/share/hashcat/rules"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        roots.push(home.join(".local/share/hashcat/rules"));
        roots.push(home.join(".hashcat/rules"));
        roots.push(home.join("hashcat/rules"));
    }
    for root in &roots {
        if root.is_dir() {
            collect_rules_in_dir(root, root, &mut result, &mut seen);
        }
    }

    result.sort_by(|a, b| {
        let a_hybrid = a.label.starts_with("hybrid/");
        let b_hybrid = b.label.starts_with("hybrid/");
        a_hybrid
            .cmp(&b_hybrid)
            .then_with(|| rule_priority(&a.label).cmp(&rule_priority(&b.label)))
            .then_with(|| a.label.cmp(&b.label))
    });
    result.truncate(120);
    result
}

pub fn hashcat_version() -> Option<String> {
    let info = external_audit::probe_tool_version("hashcat");
    info.installed.then_some(info.version).flatten()
}

/// Probe hashcat, GPU/CPU devices and available wordlists.
pub fn detect_crack_environment() -> CrackEnvironment {
    let hashcat_installed = external_audit::command_exists("hashcat");
    let hashcat_version = hashcat_version();
    let hcxpcapngtool_installed = external_audit::command_exists("hcxpcapngtool");

    let nvrtc = detect_nvrtc_runtime();
    let nvrtc_env = hashcat_env(&nvrtc);
    let mut devices = Vec::new();
    if hashcat_installed {
        if let Ok((_, stdout, stderr)) = external_audit::run_capture_with_env(
            "hashcat",
            &["-I", "-m", "22000"],
            Duration::from_secs(12),
            &nvrtc_env,
        ) {
            devices = parse_hashcat_devices(&format!("{}\n{}", stdout, stderr));
        }
    }
    let has_gpu = devices.iter().any(|d| d.is_gpu);

    // WSL2 exposes the NVIDIA GPU through `/usr/lib/wsl/lib/libcuda.so.1`,
    // but not through an NVIDIA OpenCL ICD. Hashcat's CUDA backend needs
    // NVRTC (libnvrtc.so) from a CUDA toolkit installation.
    let wsl_cuda_driver = Path::new("/usr/lib/wsl/lib/libcuda.so.1").is_file();
    let gpu_hint = if !has_gpu && hashcat_installed && wsl_cuda_driver {
        if nvrtc.nvrtc_dir.is_none() {
            Some(
                "WSL2 exposes your NVIDIA GPU through CUDA, but hashcat's CUDA backend \
                 also needs NVIDIA NVRTC (libnvrtc.so). Install a CUDA NVRTC runtime \
                 (for example cuda-nvrtc-13-5) and make libnvrtc.so available, or set \
                 AETHER_NVRTC_LIB_DIR to the directory containing it. NVIDIA OpenCL is \
                 not available in WSL2."
                    .to_string(),
            )
        } else {
            Some(format!(
                "NVRTC found in {}, but hashcat still did not enumerate a GPU. Run \
                 `hashcat -I -m 22000` to inspect CUDA errors.",
                nvrtc
                    .nvrtc_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            ))
        }
    } else {
        None
    };

    CrackEnvironment {
        hashcat_installed,
        hashcat_version,
        hcxpcapngtool_installed,
        devices,
        wordlists: list_wordlists(),
        rules: list_rules(),
        has_gpu,
        nvrtc_lib_dir: nvrtc
            .nvrtc_dir
            .map(|path| path.to_string_lossy().to_string()),
        gpu_hint,
    }
}

// ─────────────────────────────────────────────────
// hashcat invocation
// ─────────────────────────────────────────────────

/// Build hashcat mode-22000 wordlist-attack arguments (default options).
pub fn build_hashcat_args(
    hash_file: &str,
    wordlist: &str,
    cracked_file: &str,
    optimized_kernel: bool,
    workload_profile: Option<u8>,
) -> Vec<String> {
    build_hashcat_args_with_options(
        hash_file,
        wordlist,
        cracked_file,
        optimized_kernel,
        workload_profile,
        &HashcatCrackOptions::default(),
    )
    .unwrap_or_default()
}

fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Build hashcat mode-22000 arguments for wordlist, rule-based wordlist, mask,
/// and hybrid attacks. Returns a descriptive error for invalid combinations.
pub fn build_hashcat_args_with_options(
    hash_file: &str,
    wordlist: &str,
    cracked_file: &str,
    optimized_kernel: bool,
    workload_profile: Option<u8>,
    options: &HashcatCrackOptions,
) -> Result<Vec<String>, String> {
    let mode = HashcatAttackMode::parse(Some(options.attack_mode.as_str()))?;
    let wordlist = wordlist.trim();

    if mode.needs_wordlist() && wordlist.is_empty() {
        return Err("This attack mode requires a wordlist.".to_string());
    }

    let mask = non_empty_trimmed(options.mask.as_deref()).map(str::to_string);
    if matches!(
        mode,
        HashcatAttackMode::Mask
            | HashcatAttackMode::HybridWordlistMask
            | HashcatAttackMode::HybridMaskWordlist
    ) && mask.is_none()
    {
        return Err("Mask/hybrid attacks require a mask (e.g. ?u?l?l?l?l?d?d).".to_string());
    }

    let rule_file = non_empty_trimmed(options.rule_file.as_deref());
    if let Some(rule) = rule_file {
        if mode == HashcatAttackMode::Mask {
            return Err(
                "Hashcat rules apply to wordlists; choose a wordlist or hybrid attack mode."
                    .to_string(),
            );
        }
        let path = Path::new(rule);
        if !path.is_file() {
            return Err(format!("Rule file not found: {}", path.display()));
        }
    }

    let custom_charset = non_empty_trimmed(options.custom_charset1.as_deref());
    let min_len = options.increment_min.filter(|v| *v > 0);
    let max_len = options.increment_max.filter(|v| *v > 0);
    if let (Some(min), Some(max)) = (min_len, max_len) {
        if min > max {
            return Err(format!(
                "Increment min length ({}) cannot exceed max length ({}).",
                min, max
            ));
        }
    }
    if max_len.is_some_and(|v| v > 64) {
        return Err("Increment max length cannot exceed 64.".to_string());
    }

    let mut args = vec![
        "-m".to_string(),
        "22000".to_string(),
        "-a".to_string(),
        mode.code().to_string(),
        "--quiet".to_string(),
        "--status".to_string(),
        "--status-json".to_string(),
        "--status-timer=1".to_string(),
        "--potfile-disable".to_string(),
        "--restore-disable".to_string(),
        "--outfile".to_string(),
        cracked_file.to_string(),
        "--outfile-format".to_string(),
        "1,2".to_string(),
    ];
    if optimized_kernel {
        args.push("-O".to_string());
    }
    if let Some(profile) = workload_profile.filter(|p| (1..=4).contains(p)) {
        args.push("-w".to_string());
        args.push(profile.to_string());
    }
    if let Some(charset) = custom_charset {
        args.push("-1".to_string());
        args.push(charset.to_string());
    }
    if let Some(rule) = rule_file {
        args.push("-r".to_string());
        args.push(rule.to_string());
    }
    if matches!(
        mode,
        HashcatAttackMode::Mask
            | HashcatAttackMode::HybridWordlistMask
            | HashcatAttackMode::HybridMaskWordlist
    ) {
        if options.increment || min_len.is_some() || max_len.is_some() {
            args.push("--increment".to_string());
            if let Some(min) = min_len {
                args.push("--increment-min".to_string());
                args.push(min.to_string());
            }
            if let Some(max) = max_len {
                args.push("--increment-max".to_string());
                args.push(max.to_string());
            }
        }
    }

    args.push(hash_file.to_string());
    match mode {
        HashcatAttackMode::Wordlist => args.push(wordlist.to_string()),
        HashcatAttackMode::Mask => args.push(mask.unwrap_or_default()),
        HashcatAttackMode::HybridWordlistMask => {
            args.push(wordlist.to_string());
            args.push(mask.unwrap_or_default());
        }
        HashcatAttackMode::HybridMaskWordlist => {
            args.push(mask.unwrap_or_default());
            args.push(wordlist.to_string());
        }
    }
    Ok(args)
}

/// Human-readable description of an attack configuration for UI/status text.
pub fn describe_attack_options(options: &HashcatCrackOptions) -> String {
    let Ok(mode) = HashcatAttackMode::parse(Some(options.attack_mode.as_str())) else {
        return "hashcat".to_string();
    };
    let mut parts = vec![mode.label().to_string()];
    if let Some(rule) = non_empty_trimmed(options.rule_file.as_deref()) {
        let name = Path::new(rule)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(rule);
        parts.push(format!("rules: {}", name));
    }
    if let Some(mask) = non_empty_trimmed(options.mask.as_deref()) {
        if mode != HashcatAttackMode::Wordlist {
            parts.push(format!("mask {}", mask));
        }
    }
    parts.join(" · ")
}

// ─────────────────────────────────────────────────
// Live status parsing
// ─────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashcatDeviceSnapshot {
    pub device_id: u32,
    pub name: String,
    pub kind: String,
    pub speed_hps: u64,
    pub temp_c: Option<i32>,
    pub util_pct: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashcatLiveStatus {
    pub session: Option<String>,
    pub status_code: i32,
    pub progress_current: u64,
    pub progress_total: u64,
    pub recovered: u32,
    pub total_hashes: u32,
    pub devices: Vec<HashcatDeviceSnapshot>,
    pub time_running: u64,
    pub eta_secs: Option<u64>,
}

fn json_u64(value: &serde_json::Value, key: &str) -> Option<u64> {
    value.get(key).and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_f64().map(|f| f.max(0.0) as u64))
            .or_else(|| v.as_i64().map(|i| i.max(0) as u64))
    })
}

/// Parse one `--status-json` line from hashcat stdout. Returns `None` for
/// normal output lines (candidate hits, banners, warnings).
pub fn parse_hashcat_status_line(line: &str) -> Option<HashcatLiveStatus> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') || !trimmed.contains("\"status\"") {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let status_code = value.get("status")?.as_i64()? as i32;
    let progress = value.get("progress").and_then(|v| v.as_array());
    let progress_current = progress
        .and_then(|a| a.first())
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
        .unwrap_or(0);
    let progress_total = progress
        .and_then(|a| a.get(1))
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
        .unwrap_or(0);

    let recovered_hashes = value.get("recovered_hashes").and_then(|v| v.as_array());
    let recovered = recovered_hashes
        .and_then(|a| a.first())
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let total_hashes = recovered_hashes
        .and_then(|a| a.get(1))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;

    let mut devices = Vec::new();
    if let Some(arr) = value.get("devices").and_then(|v| v.as_array()) {
        for dev in arr {
            let device_id = dev.get("device_id").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let name = dev
                .get("device_name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let kind = dev
                .get("device_type")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown")
                .to_string();
            let speed_hps = json_u64(dev, "speed").unwrap_or(0);
            let temp_c = dev.get("temp").and_then(|v| v.as_i64()).and_then(|t| {
                if t >= 0 {
                    Some(t as i32)
                } else {
                    None
                }
            });
            let util_pct = dev.get("util").and_then(|v| v.as_i64()).and_then(|u| {
                if u >= 0 {
                    Some(u as i32)
                } else {
                    None
                }
            });
            devices.push(HashcatDeviceSnapshot {
                device_id,
                name,
                kind,
                speed_hps,
                temp_c,
                util_pct,
            });
        }
    }

    let time_running = json_u64(&value, "time_running").unwrap_or(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let eta_secs = json_u64(&value, "estimated_stop").and_then(|stop| {
        if stop > now && stop < now + 86_400 * 365 {
            Some(stop - now)
        } else {
            None
        }
    });

    Some(HashcatLiveStatus {
        session: value
            .get("session")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        status_code,
        progress_current,
        progress_total,
        recovered,
        total_hashes,
        devices,
        time_running,
        eta_secs,
    })
}

// ─────────────────────────────────────────────────
// Cracked results parsing
// ─────────────────────────────────────────────────

fn decode_hashcat_plaintext(plain: &str) -> String {
    let trimmed = plain.trim();
    if trimmed.starts_with("$HEX[") && trimmed.ends_with(']') {
        let hex = &trimmed[5..trimmed.len() - 1];
        if let Some(bytes) = external_audit::hex_decode_string(hex) {
            return String::from_utf8_lossy(&bytes).to_string();
        }
    }
    trimmed.to_string()
}

/// Parse one `hash:plaintext` line from hashcat `--outfile-format 1,2`.
pub fn parse_cracked_line(line: &str) -> Option<CrackedEntry> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return None;
    }
    let (hash, plain) = trimmed.split_once(':')?;
    if hash.trim().is_empty() {
        return None;
    }
    Some(CrackedEntry {
        hash: hash.trim().to_string(),
        plaintext: decode_hashcat_plaintext(plain),
    })
}

pub fn read_cracked_file(path: &Path) -> Vec<CrackedEntry> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries: Vec<CrackedEntry> = Vec::new();
    let mut seen = HashSet::new();
    for line in content.lines() {
        if let Some(entry) = parse_cracked_line(line) {
            if seen.insert(entry.hash.clone()) {
                entries.push(entry);
            }
        }
    }
    entries
}

/// True when the file looks like a hashcat mode-22000 hash file.
pub fn is_wpa_hash_file(path: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    content
        .lines()
        .any(|line| external_audit::parse_wpa_hash_line(line).is_some())
}

pub fn count_wpa_hashes(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|content| {
            content
                .lines()
                .filter(|line| external_audit::parse_wpa_hash_line(line).is_some())
                .count()
        })
        .unwrap_or(0)
}

// ─────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hashcat_device_list() {
        let sample = r#"
OpenCL Info:
============

OpenCL Platform ID #1
  Vendor..: The pocl project
  Name....: Portable Computing Language
  Version.: OpenCL 3.0 PoCL

  Backend Device ID #01
    Type...........: GPU
    Vendor.ID......: 32
    Vendor.........: NVIDIA Corporation
    Name...........: NVIDIA GeForce RTX 4090
    Version........: OpenCL 3.0 CUDA
    Memory.Total...: 24564 MB (limited to 6141 MB allocatable in one block)

  Backend Device ID #02
    Type...........: CPU
    Vendor.ID......: 128
    Vendor.........: GenuineIntel
    Name...........: cpu-haswell-Intel(R) Core(TM) i9-14900K
    Memory.Total...: 60207 MB (limited to 30103 MB allocatable in one block)
"#;
        let devices = parse_hashcat_devices(sample);
        assert_eq!(devices.len(), 2);
        assert!(devices[0].is_gpu);
        assert_eq!(devices[0].kind, "GPU");
        assert_eq!(devices[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(devices[0].memory_mb, Some(24564));
        assert_eq!(devices[0].vendor.as_deref(), Some("NVIDIA Corporation"));
        assert!(!devices[1].is_gpu);
        assert_eq!(devices[1].kind, "CPU");
        assert_eq!(devices[1].memory_mb, Some(60207));
    }

    #[test]
    fn parses_cuda_device_list_as_gpu() {
        // Actual `hashcat -I -m 22000` output on WSL2 with NVRTC available:
        // the CUDA device section has no `Type: GPU` line.
        let sample = r#"
CUDA Info:
==========

CUDA.Version.: 13.5

Backend Device ID #01
  Name...........: NVIDIA GeForce RTX 4090
  Processor(s)...: 128
  Preferred.Thrd.: 32
  Clock..........: 2535
  Memory.Total...: 24563 MB
  Memory.Free....: 22988 MB
  Memory.Unified.: 0
  Local.Memory...: 99 KB
  Cache.Size.....: 72 MB
  PCI.Addr.BDFe..: 0000:01:00.0

OpenCL Info:
============

OpenCL Platform ID #1
  Vendor..: The pocl project
  Name....: Portable Computing Language
  Version.: OpenCL 3.0 PoCL

  Backend Device ID #02
    Type...........: CPU
    Vendor.ID......: 128
    Vendor.........: GenuineIntel
    Name...........: cpu-haswell-Intel(R) Core(TM) i9-14900K
    Memory.Total...: 60207 MB (limited to 30103 MB allocatable in one block)
"#;
        let devices = parse_hashcat_devices(sample);
        assert_eq!(devices.len(), 2);
        assert!(devices[0].is_gpu);
        assert_eq!(devices[0].kind, "GPU (CUDA)");
        assert_eq!(devices[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(devices[0].vendor.as_deref(), Some("NVIDIA"));
        assert_eq!(devices[0].memory_mb, Some(24563));
        assert!(!devices[1].is_gpu);
        assert_eq!(devices[1].kind, "CPU");
        assert_eq!(devices[1].name, "cpu-haswell-Intel(R) Core(TM) i9-14900K");
        assert_eq!(devices[1].memory_mb, Some(60207));
    }

    #[test]
    fn parses_hashcat_status_json() {
        let line = r#"{ "session": "hashcat", "guess": { "guess_base": "rockyou.txt" }, "status": 3, "target": "WPA*02*abc", "progress": [12345, 100000], "recovered_hashes": [0, 1], "devices": [ { "device_id": 1, "device_name": "NVIDIA GeForce RTX 4090", "device_type": "GPU", "speed": 1250000000, "temp": 62, "util": 98 } ], "time_start": 1700000000, "time_running": 12, "estimated_stop": 1700000080 }"#;
        let status = parse_hashcat_status_line(line).expect("valid status line");
        assert_eq!(status.status_code, 3);
        assert_eq!(status.progress_current, 12345);
        assert_eq!(status.progress_total, 100000);
        assert_eq!(status.recovered, 0);
        assert_eq!(status.total_hashes, 1);
        assert_eq!(status.devices.len(), 1);
        assert_eq!(status.devices[0].speed_hps, 1_250_000_000);
        assert_eq!(status.devices[0].temp_c, Some(62));
        assert_eq!(status.devices[0].util_pct, Some(98));
        assert_eq!(status.time_running, 12);
    }

    #[test]
    fn ignores_non_status_lines() {
        assert!(parse_hashcat_status_line("5f4dcc3b5aa765d61d8327deb882cf99:password").is_none());
        assert!(parse_hashcat_status_line("Session..........: hashcat").is_none());
        assert!(parse_hashcat_status_line("{not json").is_none());
    }

    #[test]
    fn parses_cracked_lines_and_hex_plaintext() {
        let entry = parse_cracked_line("WPA*02*abc:supersecret\n").unwrap();
        assert_eq!(entry.hash, "WPA*02*abc");
        assert_eq!(entry.plaintext, "supersecret");

        let hex = parse_cracked_line("WPA*02*abc:$HEX[70617373776f7264]").unwrap();
        assert_eq!(hex.plaintext, "password");

        assert!(parse_cracked_line("no-separator").is_none());
    }

    #[test]
    fn builds_hashcat_args() {
        let args = build_hashcat_args(
            "/tmp/a.22000",
            "/usr/share/wordlists/rockyou.txt",
            "/tmp/a.cracked.txt",
            true,
            Some(3),
        );
        assert!(args.windows(2).any(|w| w == ["-m", "22000"]));
        assert!(args.windows(2).any(|w| w == ["-a", "0"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--outfile", "/tmp/a.cracked.txt"]));
        assert!(args.windows(2).any(|w| w == ["--outfile-format", "1,2"]));
        assert!(args.iter().any(|a| a == "-O"));
        assert!(args.windows(2).any(|w| w == ["-w", "3"]));
        assert!(args.iter().any(|a| a == "--status-json"));
        assert_eq!(args[args.len() - 2], "/tmp/a.22000");
        assert_eq!(args[args.len() - 1], "/usr/share/wordlists/rockyou.txt");
    }

    #[test]
    fn builds_rule_attack_args() {
        let rule_dir = std::env::temp_dir().join("aether-crack-test");
        let _ = std::fs::create_dir_all(&rule_dir);
        let rule = rule_dir.join("best64.rule");
        std::fs::write(&rule, ":\n").unwrap();
        let options = HashcatCrackOptions {
            attack_mode: "wordlist".into(),
            rule_file: Some(rule.to_string_lossy().to_string()),
            ..Default::default()
        };
        let args = build_hashcat_args_with_options(
            "/tmp/a.22000",
            "/usr/share/wordlists/rockyou.txt",
            "/tmp/a.cracked.txt",
            true,
            Some(3),
            &options,
        )
        .unwrap();
        assert!(args.windows(2).any(|w| w == ["-a", "0"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-r", rule.to_string_lossy().as_ref()]));
        assert_eq!(args[args.len() - 2], "/tmp/a.22000");
        assert_eq!(args[args.len() - 1], "/usr/share/wordlists/rockyou.txt");
        let _ = std::fs::remove_file(&rule);
    }

    #[test]
    fn builds_mask_attack_args_with_charset_and_increment() {
        let options = HashcatCrackOptions {
            attack_mode: "mask".into(),
            mask: Some("?1?1?1?1?1?1".into()),
            custom_charset1: Some("?l?u?d?s".into()),
            increment: true,
            increment_min: Some(6),
            increment_max: Some(8),
            ..Default::default()
        };
        let args = build_hashcat_args_with_options(
            "/tmp/a.22000",
            "",
            "/tmp/a.cracked.txt",
            true,
            Some(3),
            &options,
        )
        .unwrap();
        assert!(args.windows(2).any(|w| w == ["-a", "3"]));
        assert!(args.windows(2).any(|w| w == ["-1", "?l?u?d?s"]));
        assert!(args.iter().any(|a| a == "--increment"));
        assert!(args.windows(2).any(|w| w == ["--increment-min", "6"]));
        assert!(args.windows(2).any(|w| w == ["--increment-max", "8"]));
        assert_eq!(args[args.len() - 2], "/tmp/a.22000");
        assert_eq!(args[args.len() - 1], "?1?1?1?1?1?1");
    }

    #[test]
    fn builds_hybrid_args_and_rejects_bad_options() {
        let wordlist_mask = HashcatCrackOptions {
            attack_mode: "hybrid_wordlist_mask".into(),
            mask: Some("?d?d".into()),
            ..Default::default()
        };
        let args = build_hashcat_args_with_options(
            "/tmp/a.22000",
            "/tmp/w.txt",
            "/tmp/a.cracked.txt",
            false,
            None,
            &wordlist_mask,
        )
        .unwrap();
        assert!(args.windows(2).any(|w| w == ["-a", "6"]));
        assert_eq!(
            &args[args.len() - 3..],
            ["/tmp/a.22000", "/tmp/w.txt", "?d?d"]
        );

        let mask_wordlist = HashcatCrackOptions {
            attack_mode: "hybrid_mask_wordlist".into(),
            mask: Some("?d?d".into()),
            ..Default::default()
        };
        let args = build_hashcat_args_with_options(
            "/tmp/a.22000",
            "/tmp/w.txt",
            "/tmp/a.cracked.txt",
            false,
            None,
            &mask_wordlist,
        )
        .unwrap();
        assert!(args.windows(2).any(|w| w == ["-a", "7"]));
        assert_eq!(
            &args[args.len() - 3..],
            ["/tmp/a.22000", "?d?d", "/tmp/w.txt"]
        );

        let missing_mask = HashcatCrackOptions {
            attack_mode: "mask".into(),
            ..Default::default()
        };
        assert!(build_hashcat_args_with_options(
            "/tmp/a.22000",
            "",
            "/tmp/a.cracked.txt",
            false,
            None,
            &missing_mask
        )
        .is_err());

        let bad_lengths = HashcatCrackOptions {
            attack_mode: "mask".into(),
            mask: Some("?d?d".into()),
            increment: true,
            increment_min: Some(9),
            increment_max: Some(4),
            ..Default::default()
        };
        assert!(build_hashcat_args_with_options(
            "/tmp/a.22000",
            "",
            "/tmp/a.cracked.txt",
            false,
            None,
            &bad_lengths
        )
        .is_err());
    }

    #[test]
    fn parses_attack_modes() {
        assert_eq!(
            HashcatAttackMode::parse(None).unwrap(),
            HashcatAttackMode::Wordlist
        );
        assert_eq!(
            HashcatAttackMode::parse(Some("rules")).unwrap(),
            HashcatAttackMode::Wordlist
        );
        assert_eq!(
            HashcatAttackMode::parse(Some("mask")).unwrap(),
            HashcatAttackMode::Mask
        );
        assert_eq!(
            HashcatAttackMode::parse(Some("hybrid-wordlist-mask")).unwrap(),
            HashcatAttackMode::HybridWordlistMask
        );
        assert_eq!(
            HashcatAttackMode::parse(Some("7")).unwrap(),
            HashcatAttackMode::HybridMaskWordlist
        );
        assert!(HashcatAttackMode::parse(Some("bogus")).is_err());
    }

    #[test]
    fn sidecar_paths() {
        assert_eq!(
            hash_file_for_capture("/tmp/captures/aether_AABBCCDDEEFF_123.pcapng"),
            "/tmp/captures/aether_AABBCCDDEEFF_123.22000"
        );
        assert_eq!(
            cracked_file_for_hash("/tmp/captures/aether_AABBCCDDEEFF_123.22000"),
            "/tmp/captures/aether_AABBCCDDEEFF_123.cracked.txt"
        );
    }
}
