//! Tauri IPC command handlers for network operations.
//!
//! All commands are async and run subprocess / sysfs I/O on Tokio's blocking pool
//! so the GTK/WebKitGTK main UI thread never freezes.

use crate::error::AetherError;
use crate::network::{
    EnvironmentInfo, InterfaceMode, InterfaceModeResult, InterfaceScanner, ModeController,
    NetworkInterface,
};

/// List all available network interfaces.
#[tauri::command]
pub async fn list_interfaces() -> Result<Vec<NetworkInterface>, AetherError> {
    log::info!("[cmd] list_interfaces");
    tauri::async_runtime::spawn_blocking(InterfaceScanner::list_interfaces)
        .await
        .map_err(|e| AetherError::CommandFailed {
            command: "list_interfaces".into(),
            detail: e.to_string(),
        })?
}

/// List only wireless network interfaces.
#[tauri::command]
pub async fn list_wireless_interfaces() -> Result<Vec<NetworkInterface>, AetherError> {
    log::info!("[cmd] list_wireless_interfaces");
    tauri::async_runtime::spawn_blocking(InterfaceScanner::list_wireless)
        .await
        .map_err(|e| AetherError::CommandFailed {
            command: "list_wireless_interfaces".into(),
            detail: e.to_string(),
        })?
}

/// Get detailed info for a specific interface by name.
#[tauri::command]
pub async fn get_interface(name: String) -> Result<NetworkInterface, AetherError> {
    log::info!("[cmd] get_interface: {}", name);
    tauri::async_runtime::spawn_blocking(move || InterfaceScanner::get_interface(&name))
        .await
        .map_err(|e| AetherError::CommandFailed {
            command: "get_interface".into(),
            detail: e.to_string(),
        })?
}

/// Inspect runtime environment (WSL2, root privileges, default interface, wireless tools).
#[tauri::command]
pub async fn get_environment_info() -> Result<EnvironmentInfo, AetherError> {
    log::info!("[cmd] get_environment_info");
    tauri::async_runtime::spawn_blocking(InterfaceScanner::environment_info)
        .await
        .map_err(|e| AetherError::CommandFailed {
            command: "get_environment_info".into(),
            detail: e.to_string(),
        })
}

/// Toggle a wireless interface between Managed and Monitor mode.
#[tauri::command]
pub async fn toggle_interface_mode(
    interface_name: String,
) -> Result<InterfaceModeResult, AetherError> {
    log::info!("[cmd] toggle_interface_mode: {}", interface_name);
    tauri::async_runtime::spawn_blocking(move || ModeController::toggle_mode(&interface_name))
        .await
        .map_err(|e| AetherError::CommandFailed {
            command: "toggle_interface_mode".into(),
            detail: e.to_string(),
        })?
}

/// Explicitly set an interface to a specific mode ("managed" or "monitor").
#[tauri::command]
pub async fn set_interface_mode(
    interface_name: String,
    target_mode: String,
) -> Result<InterfaceModeResult, AetherError> {
    log::info!(
        "[cmd] set_interface_mode: {} → {}",
        interface_name,
        target_mode
    );

    tauri::async_runtime::spawn_blocking(move || {
        let current = InterfaceScanner::get_interface(&interface_name)?;
        let target = InterfaceMode::from_str_lossy(&target_mode);

        if target == InterfaceMode::Unknown {
            return Err(AetherError::CommandFailed {
                command: "set_interface_mode".into(),
                detail: format!(
                    "Invalid target mode '{}'. Use 'managed' or 'monitor'.",
                    target_mode
                ),
            });
        }

        if current.mode == target {
            return Ok(InterfaceModeResult {
                interface_name: interface_name.clone(),
                previous_mode: current.mode.clone(),
                current_mode: current.mode,
                success: true,
                message: format!("{} is already in {} mode.", interface_name, target),
            });
        }

        ModeController::set_mode(&interface_name, &target)?;

        let updated = InterfaceScanner::get_interface(&interface_name)?;

        let success = updated.mode == target;
        let message = if success {
            format!("Set {} to {} mode.", interface_name, target)
        } else {
            format!(
                "Command completed but {} reports '{}' instead of '{}'.",
                interface_name, updated.mode, target
            )
        };

        Ok(InterfaceModeResult {
            interface_name,
            previous_mode: current.mode,
            current_mode: updated.mode,
            success,
            message,
        })
    })
    .await
    .map_err(|e| AetherError::CommandFailed {
        command: "set_interface_mode".into(),
        detail: e.to_string(),
    })?
}
