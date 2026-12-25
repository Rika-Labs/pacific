use std::time::{Duration, Instant};

use pacific_rpc::{RpcClient, connect_ipc, methods};

fn fail(message: &str) -> ! {
    eprintln!("FAIL: {message}");
    std::process::exit(1);
}

async fn watch<T>(
    client: &RpcClient,
    method: &str,
    params: serde_json::Value,
    mut pick: impl FnMut(&serde_json::Value) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut stream = client.subscribe_checked(method, params).await.ok()?;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let item = tokio::time::timeout(left, stream.recv()).await.ok()??;
        if let Some(found) = pick(&item) {
            return Some(found);
        }
    }
}

async fn transcript(client: &RpcClient, thread: &str) -> Vec<pacific_doc::SessionMessageEntry> {
    let mut entries = Vec::new();
    let params = serde_json::json!({ "chatId": thread });
    watch(client, methods::WATCH_DOC_MESSAGES, params, |item| {
        let frame: pacific_doc::TranscriptFrame = serde_json::from_value(item.clone()).ok()?;
        pacific_doc::apply_transcript_frame(&mut entries, frame).ok()?;
        Some(())
    })
    .await;
    entries
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [port, dir, command, rest @ ..] = args.as_slice() else {
        fail("usage: relay_rig <ipc port> <data dir> <create|run|gen|replies|has> ...");
    };
    let port: u16 = port.parse().unwrap_or_else(|_| fail("bad port"));
    let client = connect_ipc(port, Some(std::path::Path::new(dir)))
        .await
        .unwrap_or_else(|err| fail(&format!("connect: {err}")));
    match (command.as_str(), rest) {
        ("create", []) => {
            let device = client
                .call(methods::LOCAL_DEVICE, serde_json::json!({}))
                .await
                .unwrap_or_else(|err| fail(&format!("LocalDevice: {err}")));
            let space = uuid::Uuid::new_v4().to_string();
            let path = std::env::temp_dir().join(format!("relay-rig-{space}"));
            std::fs::create_dir_all(&path).unwrap_or_else(|err| fail(&format!("mkdir: {err}")));
            client
                .call(
                    methods::MUTATE,
                    serde_json::json!({
                        "op": "createSpace",
                        "spaceId": space,
                        "deviceId": device["deviceId"],
                        "path": path,
                    }),
                )
                .await
                .unwrap_or_else(|err| fail(&format!("createSpace: {err}")));
            let thread = uuid::Uuid::new_v4().to_string();
            let mut attempts = 0;
            loop {
                let created = client
                    .call(
                        methods::MUTATE,
                        serde_json::json!({
                            "op": "createChat",
                            "chatId": thread,
                            "spaceId": space,
                            "config": { "harness": "mock", "model": null, "reasoning": null, "sandbox": "workspace-write" },
                        }),
                    )
                    .await;
                match created {
                    Ok(_) => break,
                    Err(err) if attempts >= 20 => fail(&format!("createChat: {err}")),
                    Err(_) => {
                        attempts += 1;
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
            }
            println!("{thread}");
        }
        ("run", [thread, prompt]) => {
            client
                .call(
                    methods::QUEUE_COMMAND,
                    serde_json::json!({
                        "chatId": thread,
                        "command": {
                            "kind": "run",
                            "messageId": uuid::Uuid::new_v4().to_string(),
                            "request": {
                                "prompt": prompt,
                                "model": null,
                                "reasoning": null,
                                "cwd": "/tmp",
                                "sandbox": "workspace-write",
                                "autoApprove": true,
                                "resume": null,
                            },
                        },
                    }),
                )
                .await
                .unwrap_or_else(|err| fail(&format!("QueueCommand: {err}")));
            println!("queued");
        }
        ("gen", [thread]) => {
            let generation = watch(&client, methods::WATCH_THREADS, serde_json::json!({}), |item| {
                item.as_array()?
                    .iter()
                    .find(|row| row.get("id").and_then(|v| v.as_str()) == Some(thread.as_str()))
                    .map(|row| row.get("roomGen").and_then(|v| v.as_u64()).unwrap_or(0))
            })
            .await;
            println!("{}", generation.unwrap_or_else(|| fail("no such thread")));
        }
        ("replies", [thread]) => {
            let entries = transcript(&client, thread).await;
            let done = entries
                .iter()
                .filter(|entry| {
                    entry.role == pacific_doc::MessageRole::Assistant
                        && entry.status == Some(pacific_doc::MessageStatus::Complete)
                })
                .count();
            println!("{done}");
        }
        ("has", [thread, text]) => {
            let entries = transcript(&client, thread).await;
            let found = entries
                .iter()
                .any(|entry| serde_json::to_string(entry).is_ok_and(|json| json.contains(text.as_str())));
            println!("{found}");
        }
        _ => fail("unknown command"),
    }
}
