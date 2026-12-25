const QUIESCE_BUSY_EXIT: i32 = 75;

pub async fn quiesce_cli(ipc_port: u16, data_dir: &std::path::Path) -> anyhow::Result<()> {
    quiesce_cli_opts(ipc_port, data_dir, false, false).await
}

pub async fn quiesce_cli_opts(
    ipc_port: u16,
    data_dir: &std::path::Path,
    park: bool,
    force_checkpoint: bool,
) -> anyhow::Result<()> {
    let client = pacific_rpc::connect_ipc(ipc_port, Some(data_dir))
        .await
        .map_err(|e| anyhow::anyhow!("no engine listening on 127.0.0.1:{ipc_port} ({e})"))?;
    let mut params = serde_json::Map::new();
    if park {
        params.insert("park".into(), serde_json::Value::Bool(true));
    }
    if force_checkpoint {
        params.insert("forceCheckpoint".into(), serde_json::Value::Bool(true));
    }
    let reply = client
        .call(
            pacific_rpc::methods::QUIESCE_FOR_SLEEP,
            serde_json::Value::Object(params),
        )
        .await
        .map_err(|e| anyhow::anyhow!("QuiesceForSleep failed: {e}"))?;
    if reply["quiesced"].as_bool() == Some(true) {
        if reply["parked"].as_bool() == Some(true) {
            println!("parked");
        } else {
            println!("quiesced");
        }
        return Ok(());
    }
    eprintln!(
        "busy: {}",
        reply["busy"].as_str().unwrap_or("the engine is busy")
    );
    std::process::exit(QUIESCE_BUSY_EXIT);
}

pub async fn wake_cli(
    ipc_port: u16,
    data_dir: &std::path::Path,
    abort_sleep: bool,
) -> anyhow::Result<()> {
    let client = pacific_rpc::connect_ipc(ipc_port, Some(data_dir))
        .await
        .map_err(|e| anyhow::anyhow!("no engine listening on 127.0.0.1:{ipc_port} ({e})"))?;
    let reply = client
        .call(
            pacific_rpc::methods::WAKE_FROM_SLEEP,
            serde_json::json!({ "abortSleep": abort_sleep }),
        )
        .await
        .map_err(|e| anyhow::anyhow!("WakeFromSleep failed: {e}"))?;
    if reply["woke"].as_bool() == Some(true) {
        println!("woke");
        return Ok(());
    }
    anyhow::bail!("WakeFromSleep returned unexpected reply: {reply}");
}

pub async fn sync_cli(ipc_port: u16, data_dir: &std::path::Path) -> anyhow::Result<()> {
    let client = pacific_rpc::connect_ipc(ipc_port, Some(data_dir))
        .await
        .map_err(|e| {
            anyhow::anyhow!("no engine listening on 127.0.0.1:{ipc_port} ({e}) — is pacific running?")
        })?;
    let status = client
        .call(pacific_rpc::methods::SYNC_STATUS, serde_json::json!({}))
        .await
        .map_err(|e| anyhow::anyhow!("SyncStatus failed: {e}"))?;
    let now = status.get("nowMs").and_then(|v| v.as_i64()).unwrap_or(0);
    let age = |ms: i64| -> String {
        if ms <= 0 {
            return "never".into();
        }
        let s = (now - ms).max(0) / 1000;
        if s >= 3600 {
            format!("{}h{}m ago", s / 3600, (s % 3600) / 60)
        } else if s >= 60 {
            format!("{}m{}s ago", s / 60, s % 60)
        } else {
            format!("{s}s ago")
        }
    };
    let room_line = |room: Option<&serde_json::Value>| -> String {
        let Some(room) = room else {
            return "no room (dialing or edge-less)".into();
        };
        let get = |k: &str| room.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
        let rejected = get("rejected");
        format!(
            "{} pushed {} · acked {} · rejoins {} probes {} resyncs {} drops {}{}",
            if room.get("connected").and_then(|v| v.as_bool()) == Some(true) {
                "connected ·"
            } else {
                "DISCONNECTED ·"
            },
            age(get("lastPushedMs")),
            age(get("lastAckMs")),
            get("rejoins"),
            get("probes"),
            get("fullResyncs"),
            get("disconnects"),
            if rejected > 0 {
                format!(" REJECTED {rejected}")
            } else {
                String::new()
            },
        )
    };
    println!(
        "Device:    {}",
        status
            .get("deviceId")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
    );
    println!(
        "Workspace: {}",
        room_line(status.get("workspace").filter(|v| !v.is_null()))
    );
    let threads = status
        .get("chats")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if threads.is_empty() {
        println!("Threads:   none open");
    }
    let thread_line = |room: Option<&serde_json::Value>| -> String {
        let Some(room) = room else {
            return "no room (dialing or edge-less)".into();
        };
        let get = |k: &str| room.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        let resets = get("serverResets");
        let rejected = get("rejected");
        format!(
            "{} cursor {}/{} · pending {} · rows {} ({}KB) · rejoins {} drops {}{}{}",
            if room.get("connected").and_then(|v| v.as_bool()) == Some(true) {
                "connected ·"
            } else {
                "DISCONNECTED ·"
            },
            get("cursor"),
            get("headSeq"),
            get("pendingPushes"),
            get("rowCount"),
            get("rowBytes") / 1024,
            get("rejoins"),
            get("disconnects"),
            if resets > 0 {
                format!(" RESETS {resets}")
            } else {
                String::new()
            },
            if rejected > 0 {
                format!(" REJECTED {rejected}")
            } else {
                String::new()
            },
        )
    };
    for thread in &threads {
        println!(
            "Thread {}: {}",
            thread.get("chatId")
                .and_then(|v| v.as_str())
                .map(|s| &s[..s.len().min(8)])
                .unwrap_or("?"),
            thread_line(thread.get("room").filter(|v| !v.is_null()))
        );
    }
    Ok(())
}
