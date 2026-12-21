// Strict, aggregate-only exchange with Signal Deck. No radio or network access.
use serde::{Deserialize, Serialize};
use std::{fs, io::Write};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelStat {
    channel: u8,
    count: u32,
    strongest: i16,
    last: u64,
}

#[tauri::command]
pub async fn publish_channel_summary(now: u64, channels: Vec<ChannelStat>) -> Result<(), String> {
    if channels.len() > 14
        || channels.iter().any(|c| {
            !(1..=14).contains(&c.channel)
                || !(1..=65535).contains(&c.count)
                || !(-127..=-1).contains(&c.strongest)
                || c.last > now
                || now - c.last > 15_000
        })
    {
        return Err("Invalid channel summary".into());
    }

    tauri::async_runtime::spawn_blocking(move || {
        let bytes =
            serde_json::to_vec(&serde_json::json!({"version":1,"time":now,"channels":channels}))
                .map_err(|e| e.to_string())?;
        let dest = "/tmp/aether-signal-deck-v1.json";
        let temp = format!("{}.{}.{}", dest, std::process::id(), now);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        let result = file.write_all(&bytes).and_then(|_| fs::rename(&temp, dest));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result.map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}
