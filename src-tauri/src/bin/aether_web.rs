//! Standalone privileged web-server binary for Aether WiFi Analyzer.
//!
//! Run directly (with sudo or CAP_NET_RAW/CAP_NET_ADMIN) or via `bash ./aether.sh`:
//!   AETHER_HOST=127.0.0.1 AETHER_PORT=1421 sudo -E ./target/release/aether-web

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use aether_app_lib::{commands::audit_commands, web_server};

#[tokio::main]
async fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();

    log::info!(
        "Aether-Core Web v{} starting...",
        env!("CARGO_PKG_VERSION")
    );

    let cleaned = audit_commands::cleanup_orphaned_audit_tools();
    if !cleaned.is_empty() {
        log::warn!(
            "Cleaned up {} stale audit tool process(es): {}",
            cleaned.len(),
            cleaned.join("; ")
        );
    }

    let host_str = std::env::var("AETHER_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("AETHER_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1421);

    let ip: IpAddr = host_str.parse().unwrap_or_else(|_| {
        log::warn!("Invalid AETHER_HOST '{}', falling back to 127.0.0.1", host_str);
        IpAddr::from([127, 0, 0, 1])
    });
    let addr = SocketAddr::new(ip, port);

    let dist_override = std::env::var("AETHER_DIST_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let url_host = if ip.is_unspecified() {
        "localhost".to_string()
    } else {
        ip.to_string()
    };
    println!();
    println!("  ◈ Aether Web UI ready → http://{}:{}", url_host, port);
    println!("    Press Ctrl+C to stop and restore your wireless interface.");
    println!();

    if let Err(e) = web_server::serve(addr, dist_override).await {
        log::error!("Aether web server exited with error: {}", e);
        std::process::exit(1);
    }
}
