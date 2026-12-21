//! Runtime abstraction decoupling Aether's backend from Tauri's desktop WebView.
//!
//! Allows the exact same capture, audit, Pwnagotchi, and hashcat engines to emit
//! real-time events to either Tauri IPC or the standalone Axum WebSocket server.

use serde::Serialize;
use tauri::Emitter;
use tokio::sync::broadcast;

use crate::commands::{audit_commands, capture_commands, crack_commands};

/// JSON event envelope streamed to browser clients over `/api/ws`.
#[derive(Debug, Clone, Serialize)]
pub struct ServerEvent {
    pub event: String,
    pub payload: serde_json::Value,
}

/// Transport-agnostic event emitter shared across background capture/audit workers.
#[derive(Clone)]
pub enum EventSink {
    Tauri(tauri::AppHandle),
    Web(broadcast::Sender<ServerEvent>),
}

impl EventSink {
    pub fn from_tauri(app: tauri::AppHandle) -> Self {
        Self::Tauri(app)
    }

    pub fn from_web(tx: broadcast::Sender<ServerEvent>) -> Self {
        Self::Web(tx)
    }

    /// Emit a named JSON event to whichever UI transport is active.
    pub fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) -> Result<(), String> {
        match self {
            Self::Tauri(app) => app.emit(event, payload).map_err(|e| e.to_string()),
            Self::Web(tx) => {
                let value = serde_json::to_value(payload).map_err(|e| e.to_string())?;
                // Having zero connected browser tabs is normal; ignore SendError.
                let _ = tx.send(ServerEvent {
                    event: event.to_string(),
                    payload: value,
                });
                Ok(())
            }
        }
    }
}

/// Shared backend state container used by the standalone Axum web server.
pub struct AppServices {
    pub capture: capture_commands::CaptureState,
    pub eapol: audit_commands::EapolCaptureState,
    pub automation: audit_commands::AuditAutomationState,
    pub pwnagotchi: audit_commands::PwnagotchiState,
    pub hashcat: crack_commands::HashcatState,
    pub events: EventSink,
    pub event_tx: broadcast::Sender<ServerEvent>,
}

impl AppServices {
    /// Create a fresh set of backend services backed by a WebSocket broadcast hub.
    pub fn new_web() -> Self {
        let (event_tx, _) = broadcast::channel(512);
        let events = EventSink::from_web(event_tx.clone());
        Self {
            capture: capture_commands::CaptureState::new(),
            eapol: audit_commands::EapolCaptureState::new(),
            automation: audit_commands::AuditAutomationState::new(),
            pwnagotchi: audit_commands::PwnagotchiState::new(),
            hashcat: crack_commands::HashcatState::new(),
            events,
            event_tx,
        }
    }

    /// Stop all active capture, audit, Pwnagotchi, and hashcat workers on shutdown.
    pub fn cleanup_all(&self) {
        capture_commands::cleanup_state(&self.capture);
        audit_commands::cleanup_states(&self.eapol, &self.automation, &self.pwnagotchi);
        crack_commands::cleanup_state(&self.hashcat);
    }
}
