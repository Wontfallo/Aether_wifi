//! Mode controller — toggles wireless interfaces between Managed and Monitor mode.
//!
//! Toggle sequence (standard Linux wireless stack):
//!   1. Kill interfering processes  (`airmon-ng check kill` or manual)
//!   2. Bring interface down        (`ip link set <iface> down`)
//!   3. Set the new mode            (`iw <iface> set type <managed|monitor>`)
//!   4. Bring interface back up     (`ip link set <iface> up`)
//!
//! All commands require root privileges. The module detects permission errors
//! and surfaces them as `AetherError::PermissionDenied`.

use log::{debug, info};
use std::time::Duration;

use super::interface_scanner::InterfaceScanner;
use super::types::{InterfaceMode, InterfaceModeResult};
use crate::error::{AetherError, AetherResult};

const PRIVILEGED_CMD_TIMEOUT: Duration = Duration::from_secs(8);

/// Handles toggling wireless interface modes.
pub struct ModeController;

impl ModeController {
    // ─────────────────────────────────────────────
    // Public API
    // ─────────────────────────────────────────────

    /// Toggle an interface to the opposite mode.
    ///
    /// - If currently Managed → switch to Monitor.
    /// - If currently Monitor → switch to Managed.
    /// - If Unknown → attempt switch to Monitor.
    pub fn toggle_mode(interface_name: &str) -> AetherResult<InterfaceModeResult> {
        #[cfg(not(target_os = "linux"))]
        {
            return Err(AetherError::UnsupportedPlatform(
                "Mode toggling is only supported on Linux.".into(),
            ));
        }

        #[cfg(target_os = "linux")]
        {
            let iface = InterfaceScanner::get_interface(interface_name)?;

            if !iface.is_wireless {
                return Err(AetherError::CommandFailed {
                    command: format!("toggle_mode({})", interface_name),
                    detail: format!(
                        "'{}' is not a wireless interface. Mode toggling only applies to WiFi adapters.",
                        interface_name
                    ),
                });
            }

            let target_mode = iface.mode.toggled();

            info!(
                "Toggling {} from {} → {}",
                interface_name, iface.mode, target_mode
            );

            Self::set_mode(interface_name, &target_mode)?;

            // Verify the switch actually worked
            let updated = InterfaceScanner::get_interface(interface_name)?;

            let success = updated.mode == target_mode;
            let message = if success {
                format!(
                    "Successfully switched {} to {} mode.",
                    interface_name, target_mode
                )
            } else {
                format!(
                    "Mode switch command completed but verification shows '{}' instead of '{}'. \
                     The adapter or driver may not support {} mode.",
                    updated.mode, target_mode, target_mode
                )
            };

            Ok(InterfaceModeResult {
                interface_name: interface_name.to_string(),
                previous_mode: iface.mode,
                current_mode: updated.mode,
                success,
                message,
            })
        }
    }

    /// Explicitly set an interface to a specific mode (Managed or Monitor).
    pub fn set_mode(interface_name: &str, target: &InterfaceMode) -> AetherResult<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (interface_name, target);
            return Err(AetherError::UnsupportedPlatform(
                "Mode setting is only supported on Linux.".into(),
            ));
        }

        #[cfg(target_os = "linux")]
        {
            // Step 0: Only release interfering services when entering Monitor mode
            if *target == InterfaceMode::Monitor {
                Self::kill_interfering_processes(interface_name);
            }

            // Step 1: Bring the interface down
            info!("Bringing {} down...", interface_name);
            Self::run_privileged("ip", &["link", "set", interface_name, "down"])?;

            // Step 2: Set the mode via `iw`
            let iw_type = target.as_iw_type();
            info!("Setting {} type to {}...", interface_name, iw_type);
            Self::run_privileged("iw", &[interface_name, "set", "type", iw_type])?;

            // Step 3: Bring the interface back up
            info!("Bringing {} up...", interface_name);
            Self::run_privileged("ip", &["link", "set", interface_name, "up"])?;

            // Step 4: Hand interface back to NetworkManager when returning to Managed mode
            if *target == InterfaceMode::Managed {
                let _ = Self::run_privileged(
                    "nmcli",
                    &["device", "set", interface_name, "managed", "yes"],
                );
            }

            info!("Mode change complete: {} → {}", interface_name, target);
            Ok(())
        }
    }

    // ─────────────────────────────────────────────
    // Internal helpers
    // ─────────────────────────────────────────────

    /// Attempt to stop processes that interfere with monitor mode.
    ///
    /// This is the equivalent of `airmon-ng check kill`.
    /// Non-fatal — we log warnings but don't fail the operation.
    #[cfg(target_os = "linux")]
    fn kill_interfering_processes(interface_name: &str) {
        info!(
            "Checking for interfering processes on {}...",
            interface_name
        );

        // Try airmon-ng first (most thorough)
        if let Ok(output) = Self::run_privileged("airmon-ng", &["check", "kill"]) {
            debug!("airmon-ng check kill: {}", output.trim());
            return;
        }

        // Manual fallback: stop NetworkManager and wpa_supplicant
        for service in &["NetworkManager", "wpa_supplicant"] {
            match Self::run_privileged("systemctl", &["stop", service]) {
                Ok(_) => info!("Stopped {}", service),
                Err(e) => debug!("Could not stop {} (may not be running): {}", service, e),
            }
        }

        // Also try to release the interface from NetworkManager
        let _ = Self::run_privileged("nmcli", &["device", "set", interface_name, "managed", "no"]);
    }

    /// Execute a command with sudo elevation fallback, protected by a timeout.
    ///
    /// Tries the command directly first (in case we're already root),
    /// then falls back to `sudo -n`.
    #[cfg(target_os = "linux")]
    fn run_privileged(program: &str, args: &[&str]) -> AetherResult<String> {
        match InterfaceScanner::run_command_with_timeout(program, args, PRIVILEGED_CMD_TIMEOUT) {
            Ok(stdout) => Ok(stdout),
            Err(AetherError::PermissionDenied(_)) => {
                debug!("Permission denied, retrying with sudo -n...");
                Self::run_with_sudo(program, args)
            }
            Err(other) => Err(other),
        }
    }

    /// Execute a command prefixed with `sudo -n` (non-interactive) with timeout.
    #[cfg(target_os = "linux")]
    fn run_with_sudo(program: &str, args: &[&str]) -> AetherResult<String> {
        let mut sudo_args = vec!["-n", program];
        sudo_args.extend_from_slice(args);

        match InterfaceScanner::run_command_with_timeout("sudo", &sudo_args, PRIVILEGED_CMD_TIMEOUT)
        {
            Ok(stdout) => Ok(stdout),
            Err(AetherError::CommandFailed { detail, .. })
                if detail.contains("a password is required") || detail.contains("sudo:") =>
            {
                Err(AetherError::PermissionDenied(format!(
                    "Passwordless sudo is not configured for '{}'. \
                     Configure sudoers or run Aether-Core as root.",
                    program
                )))
            }
            Err(other) => Err(other),
        }
    }
}

// ─────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_toggle_logic() {
        // Verify the toggle produces the expected target
        assert_eq!(InterfaceMode::Managed.toggled(), InterfaceMode::Monitor);
        assert_eq!(InterfaceMode::Monitor.toggled(), InterfaceMode::Managed);
        assert_eq!(InterfaceMode::Unknown.toggled(), InterfaceMode::Monitor);
    }

    #[test]
    fn iw_type_strings() {
        assert_eq!(InterfaceMode::Managed.as_iw_type(), "managed");
        assert_eq!(InterfaceMode::Monitor.as_iw_type(), "monitor");
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn toggle_returns_unsupported_on_non_linux() {
        let result = ModeController::toggle_mode("wlan0");
        assert!(result.is_err());
        match result.unwrap_err() {
            AetherError::UnsupportedPlatform(_) => {} // expected
            other => panic!("Expected UnsupportedPlatform, got: {:?}", other),
        }
    }
}
