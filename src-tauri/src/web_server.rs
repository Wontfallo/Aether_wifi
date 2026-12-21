//! Standalone Axum HTTP + WebSocket server for Aether WiFi Analyzer.
//!
//! Serves the built React frontend (embedded from `../dist` via `rust-embed`,
//! with optional runtime override via `AETHER_DIST_DIR`), dispatches all 27
//! backend commands over `POST /api/invoke/{cmd}`, and streams live events
//! (`beacon-batch`, `capture-stopped`, `eapol-status`, `audit-status`,
//! `pwnagotchi-status`, `hashcat-status`) over `GET /api/ws`.
//!
//! Running the Rust backend in this mode eliminates root GTK/WebKitGTK
//! sandboxing workarounds (`xhost +local:root`, `WEBKIT_DISABLE_*`, `glycin`)
//! and lets you open Aether in any hardware-accelerated browser (including your
//! Windows host browser when running inside WSL2).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use log::{info, warn};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;

use crate::commands::{audit_commands, capture_commands, crack_commands, network_commands};
use crate::deck_summary::{self, ChannelStat};
use crate::network::attack_suite::AttackSelection;
use crate::network::crack::HashcatCrackOptions;
use crate::runtime::AppServices;

#[derive(RustEmbed)]
#[folder = "../dist"]
struct EmbeddedDist;

#[derive(Clone)]
struct WebState {
    services: Arc<AppServices>,
    dist_override: Option<PathBuf>,
}

#[derive(Serialize)]
struct ApiResponse<T: Serialize> {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn ok_json<T: Serialize>(data: T) -> Response {
    match serde_json::to_value(data) {
        Ok(v) => (
            StatusCode::OK,
            Json(ApiResponse {
                ok: true,
                data: Some(v),
                error: None,
            }),
        )
            .into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn err_json(status: StatusCode, msg: impl Into<String>) -> Response {
    (
        status,
        Json(ApiResponse::<Value> {
            ok: false,
            data: None,
            error: Some(msg.into()),
        }),
    )
        .into_response()
}

fn finish<T: Serialize, E: std::fmt::Display>(res: Result<T, E>) -> Response {
    match res {
        Ok(data) => ok_json(data),
        Err(e) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

fn parse_args<T: for<'de> Deserialize<'de>>(body: Value) -> Result<T, Response> {
    let normalized = if body.is_null() {
        serde_json::json!({})
    } else {
        body
    };
    serde_json::from_value(normalized).map_err(|e| {
        err_json(
            StatusCode::BAD_REQUEST,
            format!("Invalid command arguments: {}", e),
        )
    })
}

// ─────────────────────────────────────────────────
// Command Argument Payloads (camelCase matching Tauri IPC)
// ─────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublishChannelSummaryArgs {
    now: u64,
    channels: Vec<ChannelStat>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetInterfaceArgs {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InterfaceNameArgs {
    #[serde(alias = "interface_name")]
    interface_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetInterfaceModeArgs {
    #[serde(alias = "interface_name")]
    interface_name: String,
    #[serde(alias = "target_mode")]
    target_mode: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartCaptureArgs {
    #[serde(alias = "interface_name")]
    interface_name: String,
    #[serde(default, alias = "channel_lock")]
    channel_lock: Option<u16>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SetChannelLockArgs {
    #[serde(default)]
    channel: Option<u16>,
    #[serde(default, alias = "interface_name")]
    interface_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendDeauthArgs {
    #[serde(alias = "interface_name")]
    interface_name: String,
    bssid: String,
    #[serde(default)]
    count: Option<u32>,
    #[serde(default)]
    channel: Option<u16>,
    #[serde(default, alias = "client_mac")]
    client_mac: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartEapolCaptureArgs {
    #[serde(alias = "interface_name")]
    interface_name: String,
    #[serde(default, alias = "output_path")]
    output_path: Option<String>,
    #[serde(default)]
    bssid: Option<String>,
    #[serde(default)]
    channel: Option<u16>,
    #[serde(default)]
    engine: Option<String>,
    #[serde(default, alias = "frequency_mhz")]
    frequency_mhz: Option<u16>,
    #[serde(default)]
    ssid: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OneClickCaptureArgs {
    #[serde(alias = "interface_name")]
    interface_name: String,
    bssid: String,
    #[serde(default, alias = "deauth_count")]
    deauth_count: Option<u32>,
    #[serde(default)]
    channel: Option<u16>,
    #[serde(default, alias = "output_path")]
    output_path: Option<String>,
    #[serde(default)]
    clients: Option<Vec<String>>,
    #[serde(default, alias = "listen_window_secs")]
    listen_window_secs: Option<u64>,
    #[serde(default, alias = "retry_delay_ms")]
    retry_delay_ms: Option<u64>,
    #[serde(default, alias = "max_attempts")]
    max_attempts: Option<u32>,
    #[serde(default)]
    engine: Option<String>,
    #[serde(default, alias = "frequency_mhz")]
    frequency_mhz: Option<u16>,
    #[serde(default)]
    ssid: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PlanAuditAttacksArgs {
    #[serde(default)]
    security: Option<String>,
    #[serde(default, alias = "wps_advertised")]
    wps_advertised: Option<bool>,
    #[serde(default)]
    selection: Option<AttackSelection>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartAuditAutomationArgs {
    request: audit_commands::AuditAutomationRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartPwnagotchiArgs {
    request: audit_commands::PwnagotchiRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtractHashFileArgs {
    #[serde(alias = "pcap_path")]
    pcap_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadCrackedResultArgs {
    #[serde(alias = "hash_file")]
    hash_file: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartHashcatCrackArgs {
    #[serde(alias = "hash_file")]
    hash_file: String,
    #[serde(default)]
    wordlist: String,
    #[serde(default, alias = "optimized_kernel")]
    optimized_kernel: Option<bool>,
    #[serde(default, alias = "workload_profile")]
    workload_profile: Option<u8>,
    #[serde(default)]
    options: Option<HashcatCrackOptions>,
}

// ─────────────────────────────────────────────────
// HTTP & WebSocket Handlers
// ─────────────────────────────────────────────────

async fn health_handler() -> impl IntoResponse {
    Json(serde_json::json!({
        "status": "ok",
        "mode": "web",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn invoke_handler(
    State(state): State<WebState>,
    AxumPath(cmd): AxumPath<String>,
    body: Option<Json<Value>>,
) -> Response {
    let payload = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let svc = &state.services;

    match cmd.as_str() {
        // Signal Deck summary
        "publish_channel_summary" => match parse_args::<PublishChannelSummaryArgs>(payload) {
            Ok(a) => finish(deck_summary::publish_channel_summary(a.now, a.channels).await),
            Err(r) => r,
        },

        // Network interface management & environment
        "list_interfaces" => finish(network_commands::list_interfaces().await),
        "list_wireless_interfaces" => finish(network_commands::list_wireless_interfaces().await),
        "get_interface" => match parse_args::<GetInterfaceArgs>(payload) {
            Ok(a) => finish(network_commands::get_interface(a.name).await),
            Err(r) => r,
        },
        "get_environment_info" => finish(network_commands::get_environment_info().await),
        "toggle_interface_mode" => match parse_args::<InterfaceNameArgs>(payload) {
            Ok(a) => finish(network_commands::toggle_interface_mode(a.interface_name).await),
            Err(r) => r,
        },
        "set_interface_mode" => match parse_args::<SetInterfaceModeArgs>(payload) {
            Ok(a) => {
                finish(network_commands::set_interface_mode(a.interface_name, a.target_mode).await)
            }
            Err(r) => r,
        },

        // Packet capture & channel control
        "start_capture" => match parse_args::<StartCaptureArgs>(payload) {
            Ok(a) => finish(
                capture_commands::start_capture_impl(
                    a.interface_name,
                    a.channel_lock,
                    &svc.capture,
                    svc.events.clone(),
                )
                .await,
            ),
            Err(r) => r,
        },
        "stop_capture" => finish(
            capture_commands::stop_capture_impl(&svc.capture, svc.events.clone()).await,
        ),
        "capture_status" => finish(capture_commands::capture_status_impl(&svc.capture).await),
        "set_channel_lock" => match parse_args::<SetChannelLockArgs>(payload) {
            Ok(a) => finish(
                capture_commands::set_channel_lock_impl(a.channel, a.interface_name, &svc.capture)
                    .await,
            ),
            Err(r) => r,
        },

        // Offensive audit suite
        "send_deauth" => match parse_args::<SendDeauthArgs>(payload) {
            Ok(a) => finish(
                audit_commands::send_deauth(
                    a.interface_name,
                    a.bssid,
                    a.count,
                    a.channel,
                    a.client_mac,
                )
                .await,
            ),
            Err(r) => r,
        },
        "start_eapol_capture" => match parse_args::<StartEapolCaptureArgs>(payload) {
            Ok(a) => finish(
                audit_commands::start_eapol_capture_impl(
                    a.interface_name,
                    a.output_path,
                    a.bssid,
                    a.channel,
                    a.engine,
                    a.frequency_mhz,
                    a.ssid,
                    &svc.eapol,
                    &svc.capture,
                    svc.events.clone(),
                )
                .await,
            ),
            Err(r) => r,
        },
        "stop_eapol_capture" => finish(audit_commands::stop_eapol_capture_impl(&svc.eapol).await),
        "one_click_capture" => match parse_args::<OneClickCaptureArgs>(payload) {
            Ok(a) => finish(
                audit_commands::one_click_capture_impl(
                    a.interface_name,
                    a.bssid,
                    a.deauth_count,
                    a.channel,
                    a.output_path,
                    a.clients,
                    a.listen_window_secs,
                    a.retry_delay_ms,
                    a.max_attempts,
                    a.engine,
                    a.frequency_mhz,
                    a.ssid,
                    &svc.eapol,
                    &svc.capture,
                    svc.events.clone(),
                )
                .await,
            ),
            Err(r) => r,
        },
        "list_captured_pcaps" => finish(audit_commands::list_captured_pcaps().await),
        "get_attack_catalog" => finish(audit_commands::get_attack_catalog().await),
        "plan_audit_attacks" => match parse_args::<PlanAuditAttacksArgs>(payload) {
            Ok(a) => finish(
                audit_commands::plan_audit_attacks(a.security, a.wps_advertised, a.selection).await,
            ),
            Err(r) => r,
        },
        "start_audit_automation" => match parse_args::<StartAuditAutomationArgs>(payload) {
            Ok(a) => finish(
                audit_commands::start_audit_automation_impl(
                    a.request,
                    &svc.automation,
                    &svc.eapol,
                    &svc.pwnagotchi,
                    &svc.capture,
                    svc.events.clone(),
                )
                .await,
            ),
            Err(r) => r,
        },
        "stop_audit_automation" => {
            finish(audit_commands::stop_audit_automation_impl(&svc.automation).await)
        }
        "start_pwnagotchi" => match parse_args::<StartPwnagotchiArgs>(payload) {
            Ok(a) => finish(
                audit_commands::start_pwnagotchi_impl(
                    a.request,
                    &svc.pwnagotchi,
                    &svc.eapol,
                    &svc.automation,
                    &svc.capture,
                    svc.events.clone(),
                )
                .await,
            ),
            Err(r) => r,
        },
        "stop_pwnagotchi" => finish(audit_commands::stop_pwnagotchi_impl(&svc.pwnagotchi).await),

        // Loot Chest: hash extraction + hashcat post-processing
        "get_crack_environment" => finish(crack_commands::get_crack_environment().await),
        "extract_hash_file" => match parse_args::<ExtractHashFileArgs>(payload) {
            Ok(a) => finish(crack_commands::extract_hash_file(a.pcap_path).await),
            Err(r) => r,
        },
        "start_hashcat_crack" => match parse_args::<StartHashcatCrackArgs>(payload) {
            Ok(a) => finish(
                crack_commands::start_hashcat_crack_impl(
                    a.hash_file,
                    a.wordlist,
                    a.optimized_kernel,
                    a.workload_profile,
                    a.options,
                    &svc.hashcat,
                    svc.events.clone(),
                )
                .await,
            ),
            Err(r) => r,
        },
        "stop_hashcat_crack" => finish(crack_commands::stop_hashcat_crack_impl(&svc.hashcat).await),
        "read_cracked_result" => match parse_args::<ReadCrackedResultArgs>(payload) {
            Ok(a) => finish(crack_commands::read_cracked_result(a.hash_file).await),
            Err(r) => r,
        },

        other => err_json(
            StatusCode::NOT_FOUND,
            format!("Unknown Aether command: {}", other),
        ),
    }
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<WebState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws_client(socket, state.services))
}

async fn handle_ws_client(mut socket: WebSocket, services: Arc<AppServices>) {
    let mut rx = services.event_tx.subscribe();
    loop {
        tokio::select! {
            evt = rx.recv() => {
                match evt {
                    Ok(server_event) => {
                        let Ok(text) = serde_json::to_string(&server_event) else {
                            continue;
                        };
                        if socket.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        warn!("WebSocket client lagged by {} event(s); continuing", skipped);
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────
// Static SPA Asset Serving (Embedded or Disk Override)
// ─────────────────────────────────────────────────

fn inject_web_runtime_flag(html_bytes: Vec<u8>) -> Vec<u8> {
    let html = String::from_utf8_lossy(&html_bytes);
    const MARKER: &str = "<script>window.__AETHER_WEB__=true;</script>";
    if html.contains("__AETHER_WEB__") {
        return html_bytes;
    }
    if let Some(idx) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + MARKER.len());
        out.push_str(&html[..idx]);
        out.push_str(MARKER);
        out.push_str(&html[idx..]);
        out.into_bytes()
    } else {
        let mut out = String::with_capacity(html.len() + MARKER.len());
        out.push_str(MARKER);
        out.push_str(&html);
        out.into_bytes()
    }
}

fn read_asset(dist_override: Option<&Path>, rel_path: &str) -> Option<(Vec<u8>, String)> {
    let clean = rel_path.trim_start_matches('/');
    if clean.contains("..") {
        return None;
    }
    let mime = mime_guess::from_path(clean)
        .first_or_octet_stream()
        .to_string();

    if let Some(dir) = dist_override {
        let full = dir.join(clean);
        if full.is_file() {
            if let Ok(bytes) = std::fs::read(&full) {
                return Some((bytes, mime));
            }
        }
    }

    EmbeddedDist::get(clean).map(|f| (f.data.into_owned(), mime))
}

async fn static_handler(State(state): State<WebState>, uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let dist_dir = state.dist_override.as_deref();

    if !path.is_empty() {
        if let Some((bytes, mime)) = read_asset(dist_dir, path) {
            let body = if path == "index.html" {
                inject_web_runtime_flag(bytes)
            } else {
                bytes
            };
            return ([(header::CONTENT_TYPE, mime)], body).into_response();
        }
    }

    // SPA fallback: serve index.html for React Router routes (/spectrum, /audit, etc.)
    if let Some((bytes, _)) = read_asset(dist_dir, "index.html") {
        let body = inject_web_runtime_flag(bytes);
        return ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response();
    }

    (
        StatusCode::NOT_FOUND,
        "Aether frontend bundle not found. Run `npm run build` before building `aether-web`.",
    )
        .into_response()
}

/// Build the Axum router (exposed so integration tests can exercise it directly).
pub fn build_router(services: Arc<AppServices>, dist_override: Option<PathBuf>) -> Router {
    let state = WebState {
        services,
        dist_override,
    };

    Router::new()
        .route("/api/health", get(health_handler))
        .route("/api/invoke/{cmd}", post(invoke_handler))
        .route("/api/ws", get(ws_handler))
        .fallback(get(static_handler))
        .with_state(state)
}

/// Launch the standalone Aether web server on `addr` and shut down cleanly on Ctrl+C / SIGTERM.
pub async fn serve(addr: SocketAddr, dist_override: Option<PathBuf>) -> Result<(), String> {
    let services = Arc::new(AppServices::new_web());
    let app = build_router(Arc::clone(&services), dist_override);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Failed to bind {}: {}", addr, e))?;

    info!("Aether Web UI listening on http://{}", addr);

    let shutdown_services = Arc::clone(&services);
    let server_result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            info!("Shutdown signal received — stopping active captures & audits...");
            shutdown_services.cleanup_all();
        })
        .await
        .map_err(|e| format!("Server error: {}", e));

    // Ensure cleanup always runs even if serve exits early.
    services.cleanup_all();
    server_result
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injects_web_flag_into_index_html() {
        let html = b"<html><head><title>Aether</title></head><body></body></html>".to_vec();
        let out = String::from_utf8(inject_web_runtime_flag(html)).unwrap();
        assert!(out.contains("window.__AETHER_WEB__=true;"));
        assert!(out.contains("</head>"));
    }

    #[test]
    fn parses_camel_and_snake_case_args() {
        let camel: StartCaptureArgs = serde_json::from_value(serde_json::json!({
            "interfaceName": "wlan0",
            "channelLock": 6
        }))
        .unwrap();
        assert_eq!(camel.interface_name, "wlan0");
        assert_eq!(camel.channel_lock, Some(6));

        let snake: StartCaptureArgs = serde_json::from_value(serde_json::json!({
            "interface_name": "wlan0mon",
            "channel_lock": null
        }))
        .unwrap();
        assert_eq!(snake.interface_name, "wlan0mon");
        assert_eq!(snake.channel_lock, None);
    }
}
